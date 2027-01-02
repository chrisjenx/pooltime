//! The move drivers end to end on one machine: two fake machines (a config folder, a fake
//! `claude` and an agent folder each) around one bare origin, and a stub of the server's pack
//! routes on localhost.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::source::{self, StartCmd};
use super::target::{self, UnpackCmd};
use super::*;
use crate::fleet::proto::{PackRef, UploadState, UploadStatus};
use crate::util::now_ms;

/// Each world gets its own session (the moving marker is per process).
static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

const CHUNK: u64 = 1024;

/// A fake `claude`: logs `cwd|args`, lists the session as `agents.json` says (without a process
/// once stopped), answers a reply's restart with `answer` (then lists it idle), refuses `rm` once
/// when `refuse-rm` exists, keeps a dirty worktree named in `rm-worktree` as Claude Code does, and resumes as `$FAKE_JOB` (else the session's own job), or not at all when `fail-bg` exists.
const SCRIPT: &str = r#"echo "$PWD|$*" >> "$FAKE_DIR/calls.log"
case "$1" in
  --version) echo "2.1.353 (Claude Code)" ;;
  agents) if [ -f "$FAKE_DIR/stopped" ]; then cat "$FAKE_DIR/agents-stopped.json"; else cat "$FAKE_DIR/agents.json"; fi ;;
  stop)
    [ -f "$FAKE_DIR/fail-stop" ] && { echo "Error: could not stop $2: socket $FAKE_DIR/sock is gone"; exit 1; }
    touch "$FAKE_DIR/stopped"; echo "stopped $2" ;;
  respawn)
    rm -f "$FAKE_DIR/stopped"
    if [ -f "$FAKE_DIR/answer" ]; then
      t="$FAKE_TRANSCRIPT"
      [ -f "$FAKE_DIR/transcript-now" ] && t="$(cat "$FAKE_DIR/transcript-now")"
      if [ -f "$FAKE_DIR/clear-first" ]; then sh "$FAKE_DIR/clear-first"; t="$(cat "$FAKE_DIR/transcript-now")"; fi
      cat "$FAKE_DIR/answer" >> "$t"
      cp "$FAKE_DIR/agents-idle.json" "$FAKE_DIR/agents.json"
    fi
    echo "restarted $2" ;;
  rm)
    [ -f "$FAKE_DIR/fail-rm" ] && { echo "Error: the background service is busy" >&2; exit 1; }
    case "$*" in
      *--discard-unpushed*) ;;
      *) if [ -f "$FAKE_DIR/refuse-rm" ]; then
           echo "Error: worktree .claude/worktrees/feat has 1 unpushed commit." >&2
           echo "Run again with --discard-unpushed 7f3a9c to remove it anyway." >&2
           exit 1
         fi ;;
    esac
    # As Claude Code does: a worktree with uncommitted changes (untracked files too) is kept.
    if [ -f "$FAKE_DIR/rm-worktree" ]; then
      wt="$(cat "$FAKE_DIR/rm-worktree")"
      if [ -n "$(git -C "$wt" status --porcelain 2>/dev/null)" ]; then
        echo "kept $2 — its worktree is still at \"$wt\""
        echo "  The worktree has uncommitted changes. Deleting it would lose them."
        exit 1
      fi
    fi
    [ -n "$FAKE_REPO" ] && git -C "$FAKE_REPO" for-each-ref --format='%(refname)' refs/pooltime/moved/ > "$FAKE_DIR/refs-at-rm"
    # As Claude Code does: the worktree its job names goes too, ignored files and all; a locked
    # one refuses the job.
    wt="$(sed -n 's/.*"worktreePath":"\([^"]*\)".*/\1/p' "$FAKE_CFG/jobs/$2/state.json" 2>/dev/null)"
    if [ -n "$wt" ] && [ -d "$wt" ]; then
      [ -f "$(git -C "$wt" rev-parse --path-format=absolute --git-path locked)" ] && { echo "kept $2: its worktree is locked"; exit 1; }
      rm -rf "$wt"
    fi
    rm -rf "$FAKE_CFG/jobs/$2"
    echo "removed $2" ;;
  --bg)
    [ -f "$FAKE_DIR/fail-bg" ] && { echo "Error: the background service is busy" >&2; exit 1; }
    job="${FAKE_JOB:-$(echo "$3" | cut -c1-8)}"
    mkdir -p "$FAKE_CFG/jobs/$job"
    if [ -n "$FAKE_STATE" ]; then
      printf '{"sessionId":"%s","resumeSessionId":"%s","cwd":"%s","state":"%s"}' "$3" "$3" "$PWD" "$FAKE_STATE" > "$FAKE_CFG/jobs/$job/state.json"
    elif [ -n "$FAKE_CRON" ]; then
      printf '{"sessionId":"%s","resumeSessionId":"%s","cwd":"%s","inFlight":{"tasks":1,"kinds":["session_cron"]}}' "$3" "$3" "$PWD" > "$FAKE_CFG/jobs/$job/state.json"
    else
      printf '{"sessionId":"%s","resumeSessionId":"%s","cwd":"%s"}' "$3" "$3" "$PWD" > "$FAKE_CFG/jobs/$job/state.json"
    fi
    [ -n "$FAKE_BG_FAIL" ] && { echo "Error: timed out waiting for the session" >&2; exit 1; }
    echo "backgrounded · $job · placed-by-server" ;;
esac
"#;

/// What the stub server holds.
#[derive(Default)]
struct Store {
    uploads: HashMap<String, Up>,
    /// Chunk PUTs, as `(upload, index)`.
    puts: Vec<(String, u32)>,
    /// Content GETs.
    gets: usize,
    /// Answer pack creation with a 409.
    refuse_pack: bool,
    /// Lose the first PUT of chunk 0 (the status then says it is missing).
    lose_first: bool,
    /// Answer this many chunk PUTs, then content GETs, with a 503 (a network outage).
    fail_puts: u32,
    fail_gets: u32,
    /// Remove this file when the pack's upload starts (the fake then lists the session as
    /// running: something started it again).
    unstop_on_pack: Option<PathBuf>,
    /// Called at each chunk PUT; what it says is kept in `seen`.
    peek: Option<Box<dyn Fn() -> Option<String> + Send>>,
    seen: Vec<String>,
}

struct Up {
    move_id: String,
    size: u64,
    sha256: String,
    chunks: BTreeMap<u32, Vec<u8>>,
    complete: bool,
}

impl Up {
    fn count(&self) -> u32 {
        u32::try_from(self.size.div_ceil(CHUNK).max(1)).unwrap()
    }
    fn bytes(&self) -> Vec<u8> {
        self.chunks.values().flatten().copied().collect()
    }
    fn status(&self, id: &str) -> UploadStatus {
        UploadStatus {
            upload_id: id.into(),
            name: "pack.tar.zst".into(),
            size: self.size,
            sha256: self.sha256.clone(),
            mime: String::new(),
            chunk_size: CHUNK,
            chunks: self.count(),
            received: self.chunks.keys().copied().collect(),
            state: if self.complete {
                UploadState::Complete
            } else {
                UploadState::Receiving
            },
            path: None,
            error: None,
        }
    }
}

type Shared = Arc<Mutex<Store>>;

async fn stub() -> (Shared, String) {
    use axum::body::Bytes;
    use axum::extract::{Path as P, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post, put};
    use axum::Json;
    let store: Shared = Arc::default();
    let app = axum::Router::new()
        .route(
            "/fleet/v1/moves/{id}/pack",
            post(
                |State(s): State<Shared>, P(id): P<String>, body: Bytes| async move {
                    let req: crate::fleet::proto::UploadRequest =
                        serde_json::from_slice(&body).unwrap();
                    let mut s = s.lock().unwrap();
                    if s.refuse_pack {
                        return (StatusCode::CONFLICT, "no").into_response();
                    }
                    if let Some(f) = s.unstop_on_pack.take() {
                        let _ = std::fs::remove_file(f);
                    }
                    let uid = format!("u{:031}", s.uploads.len() + 1);
                    let up = Up {
                        move_id: id,
                        size: req.size,
                        sha256: req.sha256,
                        chunks: BTreeMap::new(),
                        complete: false,
                    };
                    let st = up.status(&uid);
                    s.uploads.insert(uid, up);
                    Json(st).into_response()
                },
            ),
        )
        .route(
            "/fleet/v1/uploads/{id}/chunks/{i}",
            put(
                |State(s): State<Shared>, P((id, i)): P<(String, u32)>, body: Bytes| async move {
                    let mut s = s.lock().unwrap();
                    s.puts.push((id.clone(), i));
                    if let Some(seen) = s.peek.as_ref().and_then(|p| p()) {
                        s.seen.push(seen);
                    }
                    if s.fail_puts > 0 {
                        s.fail_puts -= 1;
                        return StatusCode::SERVICE_UNAVAILABLE;
                    }
                    if s.lose_first && i == 0 {
                        s.lose_first = false;
                        return StatusCode::NO_CONTENT;
                    }
                    s.uploads
                        .get_mut(&id)
                        .unwrap()
                        .chunks
                        .insert(i, body.to_vec());
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/fleet/v1/uploads/{id}",
            get(|State(s): State<Shared>, P(id): P<String>| async move {
                let s = s.lock().unwrap();
                Json(s.uploads[&id].status(&id))
            }),
        )
        .route(
            "/fleet/v1/moves/{m}/pack/{id}/finish",
            post(
                |State(s): State<Shared>, P((m, id)): P<(String, String)>| async move {
                    use sha2::Digest;
                    let mut s = s.lock().unwrap();
                    let up = s.uploads.get_mut(&id).unwrap();
                    assert_eq!(up.move_id, m);
                    let hash = hex::encode(sha2::Sha256::digest(up.bytes()));
                    up.complete = hash == up.sha256 && up.chunks.len() as u32 == up.count();
                    Json(up.status(&id))
                },
            ),
        )
        .route(
            "/fleet/v1/uploads/{id}/content",
            get(
                |State(s): State<Shared>, P(id): P<String>, h: HeaderMap| async move {
                    let mut s = s.lock().unwrap();
                    s.gets += 1;
                    if s.fail_gets > 0 {
                        s.fail_gets -= 1;
                        return (StatusCode::SERVICE_UNAVAILABLE, Vec::new()).into_response();
                    }
                    let bytes = s.uploads[&id].bytes();
                    match h.get("range").and_then(|r| r.to_str().ok()) {
                        Some(r) => {
                            let from: usize = r
                                .trim_start_matches("bytes=")
                                .trim_end_matches('-')
                                .parse()
                                .unwrap();
                            (StatusCode::PARTIAL_CONTENT, bytes[from..].to_vec()).into_response()
                        }
                        None => (StatusCode::OK, bytes).into_response(),
                    }
                },
            ),
        )
        .with_state(store.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (store, format!("http://127.0.0.1:{port}"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = crate::fleet::git::command()
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

/// One machine: its config folder, fake `claude` and agent folder.
struct Machine {
    fake: PathBuf,
    cfg: PathBuf,
    ctx: Arc<MoveCtx>,
}

impl Machine {
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('|').map(|(_, a)| a.to_owned()))
            .filter(|a| !a.starts_with("agents") && !a.starts_with("--version"))
            .collect()
    }

    /// The calls, once the session was started again: a move waits for that only so long, and
    /// then ends while it goes on.
    async fn calls_with_respawn(&self) -> Vec<String> {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let calls = self.calls();
            if calls.iter().any(|c| c.starts_with("respawn")) {
                return calls;
            }
            assert!(std::time::Instant::now() < until, "no respawn in {calls:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn rec(&self, id: &str) -> AgentMove {
        self.ctx.moves.get(id).unwrap()
    }

    /// Wait for move `id`'s driver to end.
    async fn settle(&self, id: &str) -> AgentMove {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while self.ctx.driving(id) {
            assert!(std::time::Instant::now() < until, "the driver never ended");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.rec(id)
    }
}

struct World {
    _tmp: tempfile::TempDir,
    /// The temp folder's real path.
    root: PathBuf,
    link: Link,
    sid: String,
    job: String,
    /// The source's main checkout.
    repo: PathBuf,
    /// The session's folder on the source.
    folder: PathBuf,
    tgt_repo: PathBuf,
    store: Shared,
    src: Machine,
    tgt: Machine,
    /// The commits go first this way (the pack's bundle unless a test says otherwise).
    git: Mutex<crate::fleet::proto::GitPlan>,
}

fn timing(wind_down: Duration) -> Timing {
    Timing {
        wind_down,
        poll: Duration::from_millis(50),
        unsaid: Duration::from_millis(300),
        first: Duration::from_millis(300),
        first_poll: Duration::from_millis(20),
        verify: Duration::from_millis(300),
        verify_poll: Duration::from_millis(50),
        cleanup_tries: 3,
        cleanup_backoff: Duration::from_millis(20),
        git_answer_wait: Duration::from_secs(5),
        pack_max: super::pack::PACK_MAX,
    }
}

#[allow(clippy::too_many_arguments)]
fn machine(
    root: &Path,
    name: &str,
    link: &Link,
    transcript: &Path,
    repo: &Path,
    repos: BTreeMap<String, String>,
    wind_down: Duration,
) -> Machine {
    machine_in(
        root,
        name,
        link,
        transcript,
        repo,
        repos,
        wind_down,
        &root.join("home"),
        None,
    )
}

/// [`machine`] with its own home folder, reading Deploy with `deploy` (when given).
#[allow(clippy::too_many_arguments)]
fn machine_in(
    root: &Path,
    name: &str,
    link: &Link,
    transcript: &Path,
    repo: &Path,
    repos: BTreeMap<String, String>,
    wind_down: Duration,
    home: &Path,
    deploy: Option<DeployRead>,
) -> Machine {
    let fake = root.join(format!("{name}-fake"));
    let cfg = root.join(format!("{name}-cfg"));
    let state = root.join(format!("{name}-state"));
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(fake.join("claude.sh"), SCRIPT).unwrap();
    // Not `sh`: one Mac (macOS 26.7) kills `/bin/sh <file>` when its arguments pass 1 KB, as the
    // move's note to the session does. `bash`, and `claude` itself, are left alone there.
    let mut cli = ClaudeCli::new(vec![
        "bash".into(),
        fake.join("claude.sh").display().to_string(),
    ]);
    cli.config_dir = Some(cfg.clone());
    for (k, v) in [
        ("FAKE_DIR", fake.display().to_string()),
        ("FAKE_CFG", cfg.display().to_string()),
        ("FAKE_TRANSCRIPT", transcript.display().to_string()),
        ("FAKE_REPO", repo.display().to_string()),
    ] {
        cli.env.insert(k.into(), v);
    }
    let moves = Arc::new(Moves::load(
        &state,
        Arc::new(super::super::update::Shared::default()),
    ));
    let mut ctx = MoveCtx::new(
        moves,
        link.clone(),
        name.into(),
        state,
        home.to_path_buf(),
        root.join(format!("{name}-clones")),
        Box::new(move || repos.clone()),
        vec![MoveProfile {
            id: "default".into(),
            dir: cfg.clone(),
            cli,
        }],
        Arc::new(Notify::new()),
    );
    ctx.timing = timing(wind_down);
    if let Some(d) = deploy {
        ctx.deploy_compare = d.clone();
        ctx.deploy = d;
    }
    Machine {
        fake,
        cfg,
        ctx: Arc::new(ctx),
    }
}

impl World {
    /// A session (busy when `busy`) in a worktree Claude Code made (`in_worktree`) or in the
    /// main checkout, with an unpushed commit, unstaged and untracked changes, ignored notes,
    /// build output and a durable cron.
    async fn new(in_worktree: bool, busy: bool, wind_down: Duration) -> World {
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sid = format!("d71e00{n:02}-1111-4222-8333-444455556666");
        let job = sid[..8].to_owned();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();

        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        let repo = root.join("laptop/app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        write(&repo.join("README.md"), "hello\n");
        write(
            &repo.join(".gitignore"),
            ".claude/worktrees/\nnotes/\ntarget/\n",
        );
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "one"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let folder = if in_worktree {
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    "worktree-feat",
                    ".claude/worktrees/feat",
                ],
            );
            repo.join(".claude/worktrees/feat")
        } else {
            repo.clone()
        };
        write(&folder.join("src/lib.rs"), "fn a() {}\n");
        git(&folder, &["add", "-A"]);
        git(&folder, &["commit", "-qm", "unpushed"]);
        write(&folder.join("README.md"), "hello, moved\n");
        write(&folder.join("new.txt"), "untracked\n");
        write(&folder.join("notes/plan.md"), "the plan\n");
        write(&folder.join("target/big.bin"), "build output\n");
        write(
            &folder.join(".claude/scheduled_tasks.json"),
            &json!({"tasks": [
                {"id": "c1", "cron": "0 9 * * *", "prompt": "standup", "createdBySessionId": sid, "recurring": true},
                {"id": "c2", "cron": "0 10 * * *", "prompt": "other's", "createdBySessionId": "someone-else"}
            ]})
            .to_string(),
        );

        let tgt_repo = root.join("mini/app");
        std::fs::create_dir_all(tgt_repo.parent().unwrap()).unwrap();
        git(
            &root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                tgt_repo.to_str().unwrap(),
            ],
        );

        let (store, url) = stub().await;
        let link = Link::plain(&url, "t");
        let src_cfg = root.join("laptop-cfg");
        let transcript = src_cfg
            .join("projects")
            .join(conversation::slug(&folder))
            .join(format!("{sid}.jsonl"));
        let rows = [
            json!({"type": "user", "uuid": "u1", "sessionId": sid, "cwd": folder, "message": {"role": "user", "content": "work on it"}}),
            json!({"type": "assistant", "uuid": "a1", "sessionId": sid, "cwd": folder, "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "t1", "name": "Write", "input": {"file_path": folder.join("notes/written.md")}}
            ]}}),
        ];
        write(
            &transcript,
            &rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
        );
        write(&folder.join("notes/written.md"), "the session wrote this\n");
        let src = machine(
            &root,
            "laptop",
            &link,
            &transcript,
            &repo,
            BTreeMap::from([("app".to_owned(), repo.display().to_string())]),
            wind_down,
        );
        let tgt = machine(
            &root,
            "mini-1",
            &link,
            &transcript,
            &tgt_repo,
            BTreeMap::from([("app".to_owned(), tgt_repo.display().to_string())]),
            wind_down,
        );
        write(
            &src_cfg.join("jobs").join(&job).join("state.json"),
            &json!({"sessionId": sid, "name": "feat work", "state": "working", "cwd": folder, "linkScanPath": transcript}).to_string(),
        );
        if in_worktree {
            let state = src_cfg.join("jobs").join(&job).join("state.json");
            let mut v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
            v["worktreePath"] = json!(folder);
            v["worktreeBranch"] = json!("worktree-feat");
            write(&state, &v.to_string());
        }
        let row = |state: &str, status: Option<&str>| {
            let mut r = json!({"id": job, "sessionId": sid, "name": "feat work", "cwd": folder, "kind": "background", "state": state});
            if let Some(s) = status {
                r["pid"] = json!(4242);
                r["status"] = json!(s);
            }
            json!([r]).to_string()
        };
        let f = &src.fake;
        std::fs::write(
            f.join("agents.json"),
            if busy {
                row("working", Some("busy"))
            } else {
                row("done", Some("idle"))
            },
        )
        .unwrap();
        std::fs::write(f.join("agents-idle.json"), row("done", Some("idle"))).unwrap();
        std::fs::write(f.join("agents-stopped.json"), row("done", None)).unwrap();
        std::fs::write(tgt.fake.join("agents.json"), "[]").unwrap();
        World {
            _tmp: tmp,
            root: root.clone(),
            link: link.clone(),
            sid,
            job,
            repo,
            folder,
            tgt_repo,
            store,
            src,
            tgt,
            git: Mutex::new(crate::fleet::proto::GitPlan {
                way: crate::fleet::proto::GitWay::Pack,
                repo: Some("app".into()),
            }),
        }
    }

    /// Moves of this world send the commits with git, first `way`.
    fn git_first(&self, way: crate::fleet::proto::GitWay) {
        self.git.lock().unwrap().way = way;
    }

    fn git_plan(&self) -> Option<crate::fleet::proto::GitPlan> {
        Some(self.git.lock().unwrap().clone())
    }

    fn move_id(&self) -> String {
        format!("m{}aa", &self.sid[..8]).replace('-', "")
    }

    /// The session answers the wind-down message with a handover.
    fn will_answer(&self, text: &str) {
        self.will_answer_with(&[], text);
    }

    /// The session answers the wind-down message with `rows` (what it did), then `text`.
    fn will_answer_with(&self, rows: &[serde_json::Value], text: &str) {
        let asked = json!({"type": "user", "uuid": "u2", "message": {"role": "user", "content": source::WIND_DOWN}});
        let said = json!({"type": "assistant", "uuid": "a2", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}});
        let body: String = std::iter::once(&asked)
            .chain(rows)
            .chain(std::iter::once(&said))
            .map(|r| format!("{r}\n"))
            .collect();
        std::fs::write(self.src.fake.join("answer"), body).unwrap();
    }

    /// The session, working when the wind-down message comes, gets it mid-turn (a queued
    /// command attachment row), then answers.
    fn will_answer_queued(&self, text: &str) {
        let asked = json!({"type": "attachment", "uuid": "q2", "attachment": {
            "type": "queued_command", "commandMode": "prompt",
            "prompt": [{"type": "text", "text": source::WIND_DOWN}]
        }});
        let said = json!({"type": "assistant", "uuid": "a2", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}});
        std::fs::write(self.src.fake.join("answer"), format!("{asked}\n{said}\n")).unwrap();
    }

    /// The session has no schedule of its own (another's stays in the file).
    fn without_schedules(&self) {
        write(
            &self.folder.join(".claude/scheduled_tasks.json"),
            &json!({"tasks": [
                {"id": "c2", "cron": "0 10 * * *", "prompt": "other's", "createdBySessionId": "someone-else"}
            ]})
            .to_string(),
        );
    }

    /// The session's transcript on the source.
    fn transcript(&self) -> PathBuf {
        self.src
            .cfg
            .join("projects")
            .join(conversation::slug(&self.folder))
            .join(format!("{}.jsonl", self.sid))
    }

    /// Add `rows` to the session's transcript on the source.
    fn append(&self, rows: &[serde_json::Value]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(self.transcript())
            .unwrap();
        for r in rows {
            writeln!(f, "{r}").unwrap();
        }
    }

    fn start(&self, force: bool) {
        source::start(
            &self.src.ctx,
            "default",
            StartCmd {
                move_id: self.move_id(),
                session_id: self.sid.clone(),
                to: "mini-1".into(),
                force,
                rsync: false,
                tree: true,
                git: self.git_plan(),
            },
        )
        .unwrap();
    }

    /// Move the session as far as the upload.
    async fn uploaded(&self) -> AgentMove {
        self.start(true);
        let rec = self.src.settle(&self.move_id()).await;
        assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
        rec
    }

    fn unpack_cmd(&self, pack: PackRef) -> UnpackCmd {
        UnpackCmd {
            move_id: self.move_id(),
            session_id: self.sid.clone(),
            from: "laptop".into(),
            pack,
            name: "feat work".into(),
            model: Some("opus".into()),
            profile: None,
            repo: Some("app".into()),
            clone: None,
        }
    }

    /// Move the session as far as the target having it ready.
    async fn prepared(&self) -> AgentMove {
        let up = self.uploaded().await;
        target::unpack(&self.tgt.ctx, self.unpack_cmd(up.pack.unwrap())).unwrap();
        let rec = self.tgt.settle(&self.move_id()).await;
        assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
        rec
    }
}

fn index_of(calls: &[String], prefix: &str) -> usize {
    calls
        .iter()
        .position(|c| c.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix} in {calls:?}"))
}

#[tokio::test]
async fn source_winds_down_then_stops_and_uploads() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.store.lock().unwrap().lose_first = true;
    w.will_answer("Handover: dev server on :3000");
    w.src.ctx.prompts.hold(&w.sid, false);
    w.start(false);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    assert!(
        w.src.ctx.prompts.list(&w.sid).is_empty(),
        "stopped: its hooks go"
    );
    assert_eq!(
        rec.handover.as_deref(),
        Some("Handover: dev server on :3000")
    );
    assert!(rec.was_running);
    assert_eq!(rec.job_id.as_deref(), Some(w.job.as_str()));
    assert_eq!(rec.cron_ids, ["c1"]);
    assert!(rec.skipped.iter().all(|s| !s.path.starts_with("notes")));
    // The wind-down message went first (its restart delivered it), then the stop.
    let calls = w.src.calls();
    assert!(
        index_of(&calls, "respawn") < index_of(&calls, "stop"),
        "{calls:?}"
    );
    let job_state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(job_state.contains("about to move to another machine"));
    // The pack is with the server whole, sent in chunks (the lost one again).
    let pack = rec.pack.clone().unwrap();
    {
        let s = w.store.lock().unwrap();
        let up = &s.uploads[&pack.upload_id];
        assert!(up.complete);
        assert_eq!(up.size, pack.size);
        assert!(up.count() > 1);
        assert_eq!(s.puts.len() as u32, up.count() + 1);
    }
    assert!(!w.src.ctx.file(&id, "pack").exists());
    // Still marked, and replies are refused now that it is stopped.
    assert_eq!(lock::moving_to(&w.sid).as_deref(), Some("mini-1"));
    assert!(lock::refuse_reply_if_stopped(&[&w.sid]).is_err());
    // A late start of the same move is only reported again.
    w.start(false);
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Uploaded);
    lock::clear_moving(&w.sid);
}

/// The answered session's row: blocked, its process `status` as given.
fn answers_blocked(w: &World, status: &str) {
    let row = serde_json::json!([{"id": w.job, "sessionId": w.sid, "name": "feat work",
        "cwd": w.folder, "kind": "background", "state": "blocked", "pid": 4242,
        "status": status}]);
    std::fs::write(w.src.fake.join("agents-idle.json"), row.to_string()).unwrap();
}

#[tokio::test]
async fn a_handover_labelled_blocked_but_idle_counts_as_wound_down() {
    // Claude Code labels a session blocked when its handover reads as waiting on the user
    // ("wait for instructions there"); its process sits idle, not at a prompt.
    let w = World::new(true, true, Duration::from_secs(20)).await;
    answers_blocked(&w, "idle");
    w.will_answer("Handover: wait for instructions there");
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_session_at_a_prompt_after_its_handover_is_not_wound_down() {
    let w = World::new(true, true, Duration::from_millis(400)).await;
    answers_blocked(&w, "waiting");
    w.will_answer("Handover: one question first");
    w.src.ctx.prompts.hold(&w.sid, false);
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(rec.error.unwrap().contains("did not wind down"));
    assert!(!w.src.calls().iter().any(|c| c.starts_with("stop")));
    assert_eq!(w.src.ctx.prompts.list(&w.sid).len(), 1, "still at it");
}

/// Once it has answered, Claude Code lists the session as `state` with its process `status`, and its
/// job file holds `job` besides. `stop_reason` is how its answer ended.
fn answers_as(w: &World, state: &str, status: &str, job: serde_json::Value, stop_reason: &str) {
    let row = json!([{"id": w.job, "sessionId": w.sid, "name": "feat work", "cwd": w.folder,
        "kind": "background", "state": state, "pid": 4242, "status": status}]);
    std::fs::write(w.src.fake.join("agents-idle.json"), row.to_string()).unwrap();
    job_says(w, job);
    let asked = json!({"type": "user", "uuid": "u2",
        "message": {"role": "user", "content": source::WIND_DOWN}});
    let said = json!({"type": "assistant", "uuid": "a2", "message": {"role": "assistant",
        "stop_reason": stop_reason, "content": [{"type": "text", "text": "Handover: nothing"}]}});
    std::fs::write(w.src.fake.join("answer"), format!("{asked}\n{said}\n")).unwrap();
}

/// Set `fields` in the session's job file.
fn job_says(w: &World, fields: serde_json::Value) {
    let file = w.src.cfg.join("jobs").join(&w.job).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for (k, x) in fields.as_object().unwrap() {
        v[k] = x.clone();
    }
    // Whole at once, as Claude Code writes it: a move may be reading it.
    let new = file.with_extension("new");
    write(&new, &v.to_string());
    std::fs::rename(new, file).unwrap();
}

/// The job file of a session between turns with `tasks` tasks of `kinds` in flight.
fn between_turns(tasks: u32, kinds: &[&str]) -> serde_json::Value {
    json!({"tempo": "idle", "fan": [],
        "inFlight": {"tasks": tasks, "queued": 0, "kinds": kinds, "drainableMonitors": 0}})
}

#[tokio::test]
async fn a_session_still_called_working_after_its_handover_is_not_waited_for() {
    // Its transcript was written just now, so its activity is still "working" (for 90 s).
    let w = World::new(true, true, Duration::from_secs(20)).await;
    answers_as(&w, "working", "idle", between_turns(0, &[]), "end_turn");
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    assert_eq!(rec.handover.as_deref(), Some("Handover: nothing"));
    lock::clear_moving(&w.sid);
}

/// Claude Code says in its file that a turn is over only once the model told it what to call the session,
/// which may not come (#871). Its process is idle by then.
#[tokio::test]
async fn a_session_idle_since_its_handover_is_not_waited_for_without_end() {
    let active = |queued: u32| {
        let mut job = between_turns(0, &[]);
        (job["tempo"], job["inFlight"]["queued"]) = (json!("active"), json!(queued));
        job
    };
    for (state, queued) in [("working", 0), ("working", 1), ("blocked", 0)] {
        let w = World::new(true, true, Duration::from_secs(20)).await;
        answers_as(&w, state, "idle", active(queued), "end_turn");
        w.start(false);
        let rec = w.src.settle(&w.move_id()).await;
        assert_eq!(rec.step, MoveStep::Uploaded, "{state}: {:?}", rec.error);
        assert_eq!(rec.handover.as_deref(), Some("Handover: nothing"));
        lock::clear_moving(&w.sid);
    }
}

#[tokio::test]
async fn a_session_that_still_works_after_its_handover_is_never_stopped() {
    // Every case is in `source::tests::a_turn_is_over_only_when_all_says_so`.
    let cases = [
        ("working", "idle", between_turns(1, &["local_bash"])),
        // All but the status looks over while a Stop hook runs, which may send the session on.
        ("working", "busy", between_turns(0, &[])),
        ("blocked", "idle", between_turns(1, &["local_agent"])),
        ("working", "idle", between_turns(1, &["mcp_task"])),
    ];
    let rest = || between_turns(0, &[]);
    let queued = json!({"type": "queue-operation", "operation": "enqueue", "content": "one more"});
    let cases = cases.map(|(state, status, job)| (state, status, job, "end_turn", None));
    let cases = cases.into_iter().chain([
        // It called a tool, and a message waits for the end of its turn.
        ("working", "idle", rest(), "tool_use", None),
        ("working", "idle", rest(), "end_turn", Some(queued)),
    ]);
    for (state, status, job, stop_reason, then) in cases {
        let what = format!("{state}, {status}, {job}, {stop_reason}, {then:?}");
        let w = World::new(true, true, Duration::from_millis(1_500)).await;
        answers_as(&w, state, status, job, stop_reason);
        if let Some(row) = then {
            let file = w.src.fake.join("answer");
            let said = std::fs::read_to_string(&file).unwrap();
            std::fs::write(file, format!("{said}{row}\n")).unwrap();
        }
        w.start(false);
        let rec = w.src.settle(&w.move_id()).await;
        assert_eq!(rec.step, MoveStep::Failed, "{what}");
        let error = rec.error.unwrap();
        assert!(error.contains("did not wind down"), "{what}: {error}");
        let calls = w.src.calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("stop")),
            "{what}: {calls:?}"
        );
    }
}

#[tokio::test]
async fn a_move_waits_for_what_runs_in_the_background_and_goes_on_when_it_ends() {
    for (state, kind) in [
        ("working", "local_bash"),
        ("working", "local_agent"),
        ("blocked", "local_agent"),
    ] {
        let w = World::new(true, true, Duration::from_secs(60)).await;
        answers_as(&w, state, "idle", between_turns(1, &[kind]), "end_turn");
        w.start(false);
        // It looks at the answered session a few times, and leaves it alone.
        let looks = || {
            let calls = w.src.calls();
            assert!(
                !calls.iter().any(|c| c.starts_with("stop")),
                "{kind}: {calls:?}"
            );
            let log = std::fs::read_to_string(w.src.fake.join("calls.log")).unwrap_or_default();
            let after = log.split_once("|respawn").map_or("", |(_, l)| l);
            after.matches("|agents").count()
        };
        for _ in 0..1200 {
            if looks() >= 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(looks() >= 4, "{kind}");
        job_says(&w, between_turns(0, &[]));
        let rec = w.src.settle(&w.move_id()).await;
        assert_eq!(rec.step, MoveStep::Uploaded, "{kind}: {:?}", rec.error);
        lock::clear_moving(&w.sid);
    }
}

#[tokio::test]
async fn wind_down_timeout_fails_and_unlocks() {
    let w = World::new(true, true, Duration::from_millis(400)).await;
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let err = rec.error.unwrap();
    assert!(err.contains("did not wind down"), "{err}");
    assert!(err.contains("left as it was"), "{err}");
    assert!(!w.src.calls().iter().any(|c| c.starts_with("stop")));
    assert_eq!(lock::moving_to(&w.sid), None);
    // An ended move is not started again.
    assert!(source::start(
        &w.src.ctx,
        "default",
        StartCmd {
            move_id: w.move_id(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: false,
            rsync: false,
            tree: true,
            git: w.git_plan(),
        },
    )
    .is_err());
}

#[tokio::test]
async fn force_skips_wind_down() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    let rec = w.uploaded().await;
    assert_eq!(rec.handover, None);
    let calls = w.src.calls();
    assert!(!calls.iter().any(|c| c.starts_with("respawn")), "{calls:?}");
    assert!(calls.iter().any(|c| c.starts_with("stop")), "{calls:?}");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn source_failure_after_stop_respawns() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.store.lock().unwrap().refuse_pack = true;
    w.start(true);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let err = rec.error.clone().unwrap();
    assert!(err.starts_with("uploading failed"), "{err}");
    assert!(err.contains("runs again here"), "{err}");
    assert!(rec.respawned);
    let calls = w.src.calls_with_respawn().await;
    assert!(
        index_of(&calls, "stop") < index_of(&calls, "respawn"),
        "{calls:?}"
    );
    assert_eq!(lock::moving_to(&w.sid), None);
    // The move's WIP ref and pack are gone; the work tree is as it was.
    let moving = git(&w.repo, &["for-each-ref", "refs/pooltime/moving/"]);
    assert_eq!(moving, "");
    assert!(!w.src.ctx.file(&id, "pack").exists());
    assert_eq!(
        std::fs::read_to_string(w.folder.join("README.md")).unwrap(),
        "hello, moved\n"
    );
}

#[tokio::test]
async fn redelivered_unpack_does_not_redo_steps() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let rec = w.prepared().await;
    let id = w.move_id();
    let wt = rec.workdir.clone().unwrap();
    // The worktree keeps the name it had on the source.
    assert_eq!(wt, w.tgt_repo.join(".claude/worktrees").join("feat"));
    // The code, unstaged, on the session's branch; the ignored notes, not the build output.
    assert_eq!(rec.ref_name.as_deref(), Some("worktree-feat"));
    assert!(rec.created_branch);
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert!(wt.join("src/lib.rs").is_file());
    assert_eq!(git(&wt, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(
        std::fs::read_to_string(wt.join("notes/plan.md")).unwrap(),
        "the plan\n"
    );
    assert!(wt.join("notes/written.md").is_file());
    assert!(!wt.join("target/big.bin").exists());
    // The conversation under the new folder's slug, the durable cron, the folder trusted.
    let transcript = w
        .tgt
        .cfg
        .join("projects")
        .join(conversation::slug(&wt))
        .join(format!("{}.jsonl", w.sid));
    assert!(transcript.is_file());
    assert!(rec
        .installed
        .iter()
        .any(|p| w.tgt.cfg.join(p) == transcript));
    let tasks = std::fs::read_to_string(wt.join(".claude/scheduled_tasks.json")).unwrap();
    assert!(
        tasks.contains("\"c1\"") && tasks.contains(wt.to_str().unwrap()),
        "{tasks}"
    );
    let trusted = std::fs::read_to_string(w.tgt.cfg.join(".claude.json")).unwrap();
    assert!(trusted.contains(wt.to_str().unwrap()), "{trusted}");
    // Nothing started.
    assert!(w.tgt.calls().is_empty(), "{:?}", w.tgt.calls());
    assert!(!rec.started_job);

    let gets = w.store.lock().unwrap().gets;
    target::unpack(
        &w.tgt.ctx,
        w.unpack_cmd(rec.pack.clone().unwrap_or_default()),
    )
    .unwrap();
    let again = w.tgt.settle(&id).await;
    assert_eq!(again.step, MoveStep::Prepared);
    assert_eq!(again.workdir, rec.workdir);
    assert_eq!(w.store.lock().unwrap().gets, gets);
    assert!(!w
        .tgt_repo
        .join(".claude/worktrees")
        .join(format!("moved-{}-2", w.job))
        .exists());
    lock::clear_moving(&w.sid);
}

/// A checkout that comes out different from what the source captured (here: the target's git
/// rewrites a file as it hashes it) fails the move before the session starts, with the
/// difference counted (no path) and nothing left on the target.
#[tokio::test]
async fn a_checkout_that_does_not_match_fails_before_the_switch() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    git(&w.tgt_repo, &["config", "filter.shout.clean", "tr a-z A-Z"]);
    write(
        &w.tgt_repo.join(".git/info/attributes"),
        "new.txt filter=shout\n",
    );
    let up = w.uploaded().await;
    let id = w.move_id();
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.unwrap())).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let error = rec.error.unwrap();
    assert_eq!(
        error,
        "unpacking failed on mini-1: the checkout here does not match the session's (1 file \
         differs from the session's); the session stays where it was"
    );
    // Undone: no worktree, no branch, no conversation, nothing started.
    assert!(!w.tgt_repo.join(".claude/worktrees/feat").exists());
    assert_eq!(git(&w.tgt_repo, &["branch", "--list", "worktree-feat"]), "");
    assert!(rec.installed.is_empty());
    assert!(w.tgt.calls().is_empty(), "{:?}", w.tgt.calls());
    assert!(!rec.started_job);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn go_removes_stale_job_record_first() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // Another branch with unpushed commits: it stays, and both sides say so.
    git(&w.folder, &["branch", "stacked"]);
    // Started with an effort: the resume keeps it.
    let state = w.src.cfg.join("jobs").join(&w.job).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    v["respawnFlags"] = json!(["--model", "opus[1m]", "--effort", "high"]);
    std::fs::write(&state, v.to_string()).unwrap();
    let rec = w.prepared().await;
    let id = w.move_id();
    let src = w.src.rec(&id);
    assert_eq!(
        src.detail.as_deref(),
        Some(
            "the commits go in the pack; other branches with unpushed commits stay on this \
             machine, not moved: stacked"
        )
    );
    write(
        &w.tgt.cfg.join("jobs").join(&w.job).join("state.json"),
        &json!({"sessionId": w.sid, "cwd": "/Users/me/old"}).to_string(),
    );
    target::go(&w.tgt.ctx, &id).unwrap();
    let done = w.tgt.settle(&id).await;
    assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
    assert!(done.started_job);
    assert!(done.finished());
    // Started: the bundle's refs are no longer needed.
    assert_eq!(
        git(&w.tgt_repo, &["for-each-ref", "refs/pooltime/incoming/"]),
        ""
    );
    let calls = w.tgt.calls();
    let rm = index_of(&calls, &format!("rm {}", w.job));
    let resume = index_of(&calls, &format!("--bg --resume {}", w.sid));
    assert!(rm < resume, "{calls:?}");
    let wt = rec.workdir.unwrap();
    let line = &calls[resume];
    assert!(
        line.contains("--name=feat work")
            && line.contains("--model=opus")
            && line.contains("--effort=high"),
        "{line}"
    );
    assert!(
        line.contains("This session moved from laptop to mini-1"),
        "{line}"
    );
    assert!(line.contains("Branch `worktree-feat`"), "{line}");
    assert!(
        line.contains("1 other local branch with unpushed commits stayed on laptop: `stacked`."),
        "{line}"
    );
    assert!(line.contains("`0 9 * * *` standup (durable)"), "{line}");
    // It runs in the new worktree.
    let log = std::fs::read_to_string(w.tgt.fake.join("calls.log")).unwrap();
    assert!(
        log.contains(&format!("{}|--bg --resume", wt.display())),
        "{log}"
    );
    // Again: reported, never started twice.
    target::go(&w.tgt.ctx, &id).unwrap();
    w.tgt.settle(&id).await;
    let resumes = w
        .tgt
        .calls()
        .iter()
        .filter(|c| c.starts_with("--bg"))
        .count();
    assert_eq!(resumes, 1);
    lock::clear_moving(&w.sid);
}

/// What `fleet_tune` set goes along, and is there before the session's first request. The model it
/// starts with is its own, not the one it last answered on.
#[tokio::test]
async fn what_fleet_tune_set_is_there_before_the_session_starts() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let job = w.src.cfg.join("jobs").join(&w.job);
    write(
        &job.join("pooltime-tune.json"),
        r#"{"model": {"value": "sonnet", "at": 5}, "by": "lead"}"#,
    );
    write(
        &job.join("pooltime-tune.hook.json"),
        r#"{"pid": 7, "own": {"model": "claude-own-1", "effort": "high", "flag": null}}"#,
    );
    let state = job.join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    v["respawnFlags"] = json!([]);
    std::fs::write(&state, v.to_string()).unwrap();
    let up = w.uploaded().await;
    // As the server sends it.
    let unpack = UnpackCmd {
        model: None,
        ..w.unpack_cmd(up.pack.unwrap())
    };
    target::unpack(&w.tgt.ctx, unpack).unwrap();
    assert_eq!(w.tgt.settle(&w.move_id()).await.step, MoveStep::Prepared);
    let id = w.move_id();
    // The resume fails before it starts anything: what was put there is no job.
    std::fs::write(w.tgt.fake.join("fail-bg"), "").unwrap();
    target::go(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Failed);
    std::fs::remove_file(w.tgt.fake.join("fail-bg")).unwrap();
    let there = w.tgt.cfg.join("jobs").join(&w.job);
    assert!(there.join("pooltime-tune.json").exists());
    assert!(!there.join("state.json").exists());
    let calls = w.tgt.calls();
    let line = &calls[index_of(&calls, "--bg --resume")];
    assert!(line.contains("--model=claude-own-1"), "{line}");
    let flags = ["--model".to_owned(), "claude-own-1".to_owned()];
    let tuned = crate::fleet::claude::tune::current(&w.tgt.cfg, &w.job, &flags, None).unwrap();
    assert_eq!(tuned.model.as_deref(), Some("sonnet"));
    assert_eq!(tuned.from.model.as_deref(), Some("claude-own-1"));
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn go_detects_copy_started() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.prepared().await;
    let id = w.move_id();
    let mut cli = w.tgt.ctx.profiles[0].cli.clone();
    cli.env.insert("FAKE_JOB".into(), "c0pyc0py".into());
    // The same machine with a `claude` that starts copies.
    let ctx = Arc::new(MoveCtx {
        profiles: vec![MoveProfile {
            id: "default".into(),
            dir: w.tgt.cfg.clone(),
            cli,
        }],
        ..clone_ctx(&w.tgt.ctx)
    });
    target::go(&ctx, &id).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while ctx.driving(&id) && std::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rec = ctx.moves.get(&id).unwrap();
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(!rec.started_job);
    let err = rec.error.unwrap();
    assert!(err.contains("Claude Code started a copy"), "{err}");
    let calls = w.tgt.calls();
    assert!(calls.iter().any(|c| c == "stop c0pyc0py"), "{calls:?}");
    assert!(calls.iter().any(|c| c == "rm c0pyc0py"), "{calls:?}");
    // The server tries again: a failed start can be started again.
    target::go(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Running);
    lock::clear_moving(&w.sid);
}

/// The target closes its record once the server saw the session run there (and only then).
#[tokio::test]
async fn the_target_closes_its_record_when_the_server_says_the_move_is_over() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.prepared().await;
    let id = w.move_id();
    // Not running yet: refused, the record as it was.
    assert!(super::finish(&w.tgt.ctx, &id).is_err());
    assert_eq!(w.tgt.rec(&id).step, MoveStep::Prepared);
    target::go(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    super::finish(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.rec(&id);
    assert_eq!(rec.step, MoveStep::Done);
    assert!(rec.started_job);
    let p = w.tgt.ctx.moves.progress();
    assert_eq!(
        p.iter().find(|p| p.move_id == id).unwrap().step,
        MoveStep::Done
    );
    // Told again, or Go again: only reported.
    super::finish(&w.tgt.ctx, &id).unwrap();
    target::go(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Done);
    assert_eq!(
        w.tgt
            .calls()
            .iter()
            .filter(|c| c.starts_with("--bg"))
            .count(),
        1
    );
    // Still a session that came here: an older move from here never touches it.
    assert!(rec.resumed_here());
    lock::clear_moving(&w.sid);
}

/// A second context over the same machine (its records, server and folders).
fn clone_ctx(c: &MoveCtx) -> MoveCtx {
    let mut n = MoveCtx::new(
        c.moves.clone(),
        c.link.clone(),
        c.machine.clone(),
        c.state_dir.clone(),
        c.home.clone(),
        c.clone_root.clone(),
        Box::new(BTreeMap::new),
        c.profiles.clone(),
        c.nudge.clone(),
    );
    n.timing = c.timing;
    n.prompts = c.prompts.clone();
    n
}

#[tokio::test]
async fn go_flags_schedule_not_restored() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.prepared().await;
    let id = w.move_id();
    // The source had a live session cron.
    let mpath = w.tgt.ctx.file(&id, "manifest.json");
    let mut m: pack::Manifest = serde_json::from_slice(&std::fs::read(&mpath).unwrap()).unwrap();
    m.session_crons = vec![crate::fleet::claude::activity::LiveCron {
        id: Some("8570e969".into()),
        cron: "*/5 * * * *".into(),
        prompt: "check CI".into(),
        recurring: true,
        durable: false,
    }];
    std::fs::write(&mpath, serde_json::to_vec(&m).unwrap()).unwrap();
    target::go(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Running);
    assert_eq!(rec.detail.as_deref(), Some(target::NOT_RESTORED));
    assert!(rec.started_job);
    lock::clear_moving(&w.sid);

    // Armed by the resume itself: nothing flagged.
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.prepared().await;
    let id = w.move_id();
    let mpath = w.tgt.ctx.file(&id, "manifest.json");
    std::fs::write(&mpath, serde_json::to_vec(&m_for(&mpath, &m)).unwrap()).unwrap();
    let mut cli = w.tgt.ctx.profiles[0].cli.clone();
    cli.env.insert("FAKE_CRON".into(), "1".into());
    let ctx = Arc::new(MoveCtx {
        profiles: vec![MoveProfile {
            id: "default".into(),
            dir: w.tgt.cfg.clone(),
            cli,
        }],
        ..clone_ctx(&w.tgt.ctx)
    });
    target::go(&ctx, &id).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while ctx.driving(&id) && std::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rec = ctx.moves.get(&id).unwrap();
    assert_eq!(rec.step, MoveStep::Running);
    assert_eq!(rec.detail, None);
    lock::clear_moving(&w.sid);
}

type Taken = Arc<Mutex<Vec<String>>>;

/// A move's target whose Claude Code says `state` of the session it resumed, and lists it with an idle
/// process. That takes words unless the session was stopped, and has read them when `reads`. And what it
/// took.
async fn resumed_as(state: &str, reads: bool) -> (World, Arc<MoveCtx>, Taken) {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let wt = w.prepared().await.workdir.unwrap();
    let row = json!([{"id": w.job, "sessionId": w.sid, "name": "feat work", "cwd": wt,
        "kind": "background", "state": "working", "pid": 4243, "status": "idle"}]);
    for f in ["agents.json", "agents-idle.json"] {
        write(&w.tgt.fake.join(f), &row.to_string());
    }
    let talk = conversation::find(&w.tgt.cfg, &w.sid).unwrap();
    let file = w.tgt.cfg.join("jobs").join(&w.job).join("state.json");
    let sock = w.tgt.fake.join("s");
    let taken = crate::fleet::claude::reply::fake_service(&sock, move |_, _| {
        use std::io::Write;
        let stopped = std::fs::read_to_string(&file).is_ok_and(|s| s.contains("stopped"));
        if reads && !stopped {
            let mut talk = std::fs::OpenOptions::new()
                .append(true)
                .open(&talk)
                .unwrap();
            writeln!(talk, "{}", told(now_ms())).unwrap();
        }
        !stopped
    });
    let mut cli = w.tgt.ctx.profiles[0].cli.clone();
    cli.env.insert("FAKE_STATE".into(), state.into());
    cli.set_control_socket(sock);
    let profiles = vec![MoveProfile {
        id: "default".into(),
        dir: w.tgt.cfg.clone(),
        cli,
    }];
    let ctx = Arc::new(MoveCtx {
        profiles,
        ..clone_ctx(&w.tgt.ctx)
    });
    (w, ctx, taken)
}

/// The moved session's first message as its conversation has it, read at `at` (Unix ms).
fn told(at: u64) -> serde_json::Value {
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(at) * 1_000_000).unwrap();
    let at = at.format(&time::format_description::well_known::Rfc3339);
    json!({"type": "user", "timestamp": at.unwrap(), "message": {"role": "user",
        "content": "[pooltime] This session moved from laptop to mini-1. Your folder is now `x`."}})
}

async fn gone(ctx: &Arc<MoveCtx>, id: &str) -> AgentMove {
    target::go(ctx, id).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while ctx.driving(id) {
        assert!(std::time::Instant::now() < until, "the driver never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ctx.moves.get(id).unwrap()
}

/// How often the session was started again (`claude --bg` aside).
fn starts_again(w: &World) -> usize {
    let calls = w.tgt.calls();
    calls.iter().filter(|c| c.starts_with("respawn")).count()
}

/// Claude Code started the session anew before it had read its first message, and forgot that (#860).
#[tokio::test]
async fn a_first_message_that_was_lost_is_sent_once_more() {
    let (w, ctx, taken) = resumed_as("running", true).await;
    let id = w.move_id();
    let rec = gone(&ctx, &id).await;
    assert_eq!((rec.step, rec.detail), (MoveStep::Running, None));
    let all = taken.lock().unwrap().clone();
    assert_eq!(all.len(), 1);
    assert!(all[0].starts_with("[pooltime] This session moved from laptop to mini-1."));
    assert_eq!(starts_again(&w), 0);
    assert!(!ctx.file(&id, "note").exists());
    lock::clear_moving(&w.sid);

    // Lost again: that is said, and it is not sent a third time, by an agent that starts again neither.
    let (w, ctx, taken) = resumed_as("running", false).await;
    let id = w.move_id();
    let note = ctx.file(&id, "note");
    let manifest = ctx.file(&id, "manifest.json");
    let before = std::fs::read(&manifest).unwrap();
    let rec = gone(&ctx, &id).await;
    assert_eq!(rec.detail.as_deref(), Some(target::NOT_TOLD));
    assert_eq!(taken.lock().unwrap().len(), 1);
    std::fs::write(manifest, before).unwrap();
    std::fs::write(note, "[pooltime] This session moved from laptop to mini-1.").unwrap();
    let mut rec = rec;
    rec.step = MoveStep::Resuming;
    ctx.save(&mut rec).unwrap();
    let rec = gone(&ctx, &id).await;
    assert_eq!(rec.detail.as_deref(), Some(target::NOT_TOLD));
    assert_eq!(taken.lock().unwrap().len(), 1);
    lock::clear_moving(&w.sid);
}

/// Sent again only when it is sure that the session didn't get it, and that nobody stopped it.
#[tokio::test]
async fn a_first_message_that_may_have_arrived_is_not_sent_again() {
    // It has read it and ended since; Claude Code's first process of it still has it; stopped by its user.
    for (state, read) in [("running", true), ("working", false), ("stopped", false)] {
        let (w, ctx, taken) = resumed_as(state, true).await;
        if read {
            use std::io::Write;
            let talk = conversation::find(&w.tgt.cfg, &w.sid).unwrap();
            let mut talk = std::fs::OpenOptions::new().append(true).open(talk).unwrap();
            writeln!(talk, "{}", told(now_ms())).unwrap();
        }
        let rec = gone(&ctx, &w.move_id()).await;
        assert_eq!((rec.step, rec.detail), (MoveStep::Running, None), "{state}");
        assert!(taken.lock().unwrap().is_empty(), "{state}");
        assert_eq!(starts_again(&w), 0, "{state}");
        lock::clear_moving(&w.sid);
    }
    // One from an earlier move here is another message.
    let (w, ctx, taken) = resumed_as("running", true).await;
    let talk = conversation::find(&w.tgt.cfg, &w.sid).unwrap();
    let text = std::fs::read_to_string(&talk).unwrap();
    write(&talk, &format!("{text}{}\n", told(now_ms() - 3_600_000)));
    gone(&ctx, &w.move_id()).await;
    assert_eq!(taken.lock().unwrap().len(), 1);
    lock::clear_moving(&w.sid);
}

/// Its user writes to it before its lost message could go again: nothing goes into that turn, and the row
/// says that the session never got it.
#[tokio::test]
async fn a_lost_first_message_is_told_of_when_the_session_is_at_work_by_then() {
    let (w, ctx, taken) = resumed_as("running", true).await;
    let mut ctx = clone_ctx(&ctx);
    ctx.timing.first = Duration::from_secs(3);
    let (ctx, id) = (Arc::new(ctx), w.move_id());
    let listed = w.tgt.fake.join("agents.json");
    let busy = std::fs::read_to_string(&listed).unwrap();
    write(&listed, &busy.replace(r#""idle""#, r#""busy""#));
    let file = w.tgt.cfg.join("jobs").join(&w.job).join("state.json");
    target::go(&ctx, &id).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(30);
    // Each look that finds it lost lists the sessions.
    loop {
        let calls = std::fs::read_to_string(w.tgt.fake.join("calls.log")).unwrap_or_default();
        let after = calls.split_once("|--bg").map_or("", |(_, l)| l);
        if after.matches("|agents").count() >= 3 {
            break;
        }
        assert!(std::time::Instant::now() < until, "{calls}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let said = std::fs::read_to_string(&file).unwrap();
    write(&file, &said.replace("running", "working"));
    while ctx.driving(&id) {
        assert!(std::time::Instant::now() < until, "the driver never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rec = ctx.moves.get(&id).unwrap();
    assert_eq!(rec.detail.as_deref(), Some(target::NOT_TOLD));
    assert!(taken.lock().unwrap().is_empty());
    lock::clear_moving(&w.sid);
}

/// Its user stops it while its first message waits for its turn to be sent again: it stays stopped.
#[tokio::test]
async fn a_session_stopped_before_its_message_goes_again_is_not_started() {
    let (w, ctx, taken) = resumed_as("running", true).await;
    let id = w.move_id();
    // As `stop_session` does: the lock, its own note of it, then `claude stop`.
    let turn = lock::wait(&w.sid).await.unwrap();
    target::go(&ctx, &id).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while !ctx.moves.get(&id).unwrap().told_again {
        assert!(std::time::Instant::now() < until, "never sent again");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    crate::fleet::claude::jobfiles::set_stopped(&w.tgt.cfg, &w.job);
    let file = w.tgt.cfg.join("jobs").join(&w.job).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["state"] = json!("stopped");
    write(&file, &v.to_string());
    drop(turn);
    while ctx.driving(&id) {
        assert!(std::time::Instant::now() < until, "the driver never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rec = ctx.moves.get(&id).unwrap();
    assert_eq!((rec.step, rec.detail), (MoveStep::Running, None));
    assert_eq!(starts_again(&w), 0);
    assert!(taken.lock().unwrap().is_empty());
    lock::clear_moving(&w.sid);
}

/// `m`'s crons in the manifest at `path` (another move's).
fn m_for(path: &Path, m: &pack::Manifest) -> pack::Manifest {
    let mut own: pack::Manifest = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    own.session_crons = m.session_crons.clone();
    own
}

#[tokio::test]
async fn target_abort_after_start_refused() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let rec = w.prepared().await;
    let id = w.move_id();
    target::go(&w.tgt.ctx, &id).unwrap();
    w.tgt.settle(&id).await;
    let err = abort(&w.tgt.ctx, &id).unwrap_err().to_string();
    assert!(
        err.contains("already started (or is starting) on mini-1"),
        "{err}"
    );
    let after = w.tgt.settle(&id).await;
    assert_eq!(after.step, MoveStep::Running);
    assert!(after.error.unwrap().contains("already started"));
    assert!(rec.workdir.unwrap().is_dir());
    lock::clear_moving(&w.sid);

    // Before the start, an abort undoes everything the unpack made.
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let rec = w.prepared().await;
    let id = w.move_id();
    abort(&w.tgt.ctx, &id).unwrap();
    let after = w.tgt.settle(&id).await;
    assert_eq!(after.step, MoveStep::Aborted);
    let wt = rec.workdir.unwrap();
    assert!(!wt.exists());
    assert_eq!(
        git(&w.tgt_repo, &["for-each-ref", "refs/pooltime/incoming/"]),
        ""
    );
    assert_eq!(git(&w.tgt_repo, &["branch", "--list", "worktree-feat"]), "");
    assert!(rec.installed.iter().all(|p| !w.tgt.cfg.join(p).exists()));
    // And a late unpack is refused.
    assert!(target::unpack(&w.tgt.ctx, w.unpack_cmd(PackRef::default())).is_err());
    // The source runs it again.
    abort(&w.src.ctx, &id).unwrap();
    let src = w.src.settle(&id).await;
    assert_eq!(src.step, MoveStep::Aborted);
    assert!(src.respawned);
    assert_eq!(lock::moving_to(&w.sid), None);
    assert_eq!(git(&w.repo, &["for-each-ref", "refs/pooltime/moving/"]), "");
}

#[tokio::test]
async fn finish_keeps_owner_checkout_and_removes_claude_worktree() {
    for in_worktree in [true, false] {
        let w = World::new(in_worktree, false, Duration::from_secs(20)).await;
        w.uploaded().await;
        if in_worktree {
            // Its moved work is uncommitted there: `claude rm` alone would keep it.
            assert_ne!(git(&w.folder, &["status", "--porcelain"]), "");
            std::fs::write(
                w.src.fake.join("rm-worktree"),
                w.folder.to_string_lossy().as_bytes(),
            )
            .unwrap();
        }
        let id = w.move_id();
        source::finish(&w.src.ctx, &id).unwrap();
        let rec = w.src.settle(&id).await;
        assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
        assert_eq!(lock::moving_to(&w.sid), None);
        // The work is kept in a moved ref; the moving ref is gone.
        let kept = rec.ref_name.clone().unwrap();
        assert!(
            kept.starts_with(&format!("refs/pooltime/moved/{}/", w.sid)),
            "{kept}"
        );
        let code = rec.code.clone().unwrap();
        assert_eq!(git(&w.repo, &["rev-parse", &kept]), code.wip.unwrap());
        assert_eq!(git(&w.repo, &["for-each-ref", "refs/pooltime/moving/"]), "");
        assert!(w.src.calls().iter().any(|c| *c == format!("rm {}", w.job)));
        if in_worktree {
            assert!(!w.folder.exists(), "{:?}", rec.detail);
            assert_eq!(rec.detail, None);
        } else {
            assert!(w.folder.is_dir());
            assert_eq!(
                std::fs::read_to_string(w.folder.join("README.md")).unwrap(),
                "hello, moved\n"
            );
            assert!(w.folder.join("new.txt").is_file());
            // Not a worktree Claude Code made: the job goes, the owner's checkout stays.
            assert_eq!(rec.detail, None);
            // The moved durable cron left the source's file; the other's stays.
            let tasks =
                std::fs::read_to_string(w.folder.join(".claude/scheduled_tasks.json")).unwrap();
            assert!(
                !tasks.contains("\"c1\"") && tasks.contains("\"c2\""),
                "{tasks}"
            );
        }
        // Finishing again only reports.
        source::finish(&w.src.ctx, &id).unwrap();
        assert_eq!(w.src.settle(&id).await.step, MoveStep::Done);
    }
}

#[tokio::test]
async fn finish_passes_discard_unpushed_after_ref_saved() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    std::fs::write(w.src.fake.join("refuse-rm"), "").unwrap();
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
    let calls = w.src.calls();
    let first = index_of(&calls, &format!("rm {}", w.job));
    let second = index_of(&calls, &format!("rm {} --discard-unpushed 7f3a9c", w.job));
    assert!(first < second, "{calls:?}");
    let at_rm = std::fs::read_to_string(w.src.fake.join("refs-at-rm")).unwrap();
    assert_eq!(at_rm.trim(), rec.ref_name.unwrap());
}

/// A context over `m`'s machine whose `claude` has `env` set too.
fn with_env(m: &Machine, env: &[(&str, &str)]) -> Arc<MoveCtx> {
    let mut cli = m.ctx.profiles[0].cli.clone();
    for (k, v) in env {
        cli.env.insert((*k).into(), (*v).into());
    }
    Arc::new(MoveCtx {
        profiles: vec![MoveProfile {
            id: "default".into(),
            dir: m.cfg.clone(),
            cli,
        }],
        ..clone_ctx(&m.ctx)
    })
}

async fn settle_ctx(ctx: &MoveCtx, id: &str) -> AgentMove {
    let until = std::time::Instant::now() + Duration::from_secs(30);
    while ctx.driving(id) {
        assert!(std::time::Instant::now() < until, "the driver never ended");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    ctx.moves.get(id).unwrap()
}

#[tokio::test]
async fn failed_cleanup_keeps_the_marker_and_finishes_when_tried_again() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    std::fs::write(w.src.fake.join("fail-rm"), "").unwrap();
    // Waits long enough for the checks below to run between the tries.
    let mut ctx = clone_ctx(&w.src.ctx);
    ctx.timing.cleanup_backoff = Duration::from_secs(2);
    let ctx = Arc::new(ctx);
    source::finish(&ctx, &id).unwrap();
    // The first try fails: tried again, the session still marked meanwhile.
    let until = std::time::Instant::now() + Duration::from_secs(10);
    let rec = loop {
        let r = w.src.rec(&id);
        if r.detail
            .as_deref()
            .is_some_and(|d| d.contains("try 1 of 3"))
        {
            break r;
        }
        assert!(std::time::Instant::now() < until, "{:?}", r.detail);
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    assert_eq!(rec.step, MoveStep::CleaningUp);
    let detail = rec.detail.unwrap();
    // What failed, in the words of the command that did.
    assert!(
        detail.contains("the background service is busy"),
        "{detail}"
    );
    // Still marked: no reply, stop or removal starts the stopped job again.
    assert_eq!(lock::moving_to(&w.sid).as_deref(), Some("mini-1"));
    assert!(lock::refuse_reply_if_stopped(&[&w.sid]).is_err());
    assert!(w.src.ctx.profiles[0]
        .cli
        .stop_session(&w.sid)
        .await
        .is_err());
    // An abort can't take it back after the commit.
    assert!(abort(&w.src.ctx, &id).is_err());
    // It clears up: a later try finishes.
    std::fs::remove_file(w.src.fake.join("fail-rm")).unwrap();
    let rec = settle_ctx(&ctx, &id).await;
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.detail);
    assert_eq!(rec.detail, None);
    assert!(!w.folder.exists());
    assert_eq!(lock::moving_to(&w.sid), None);
    assert!(!w.src.calls().iter().any(|c| c.starts_with("respawn")));
}

#[tokio::test]
async fn a_cleanup_that_keeps_failing_gives_up_and_keeps_the_old_copy() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    std::fs::write(w.src.fake.join("fail-rm"), "").unwrap();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    // Three tries, then given up: the move is over here, the old copy kept, the note saying
    // what failed (no path).
    assert_eq!(rec.step, MoveStep::Done);
    assert_eq!(
        w.src
            .calls()
            .iter()
            .filter(|c| **c == format!("rm {}", w.job))
            .count(),
        3
    );
    let detail = rec.detail.unwrap();
    assert!(
        detail.starts_with("old copy kept on laptop: ")
            && detail.contains("the background service is busy")
            && detail.contains("(removing the session's job, tried 3 times); ")
            && detail.ends_with(&format!(
                "; remove it by hand (claude rm {} on laptop)",
                w.job
            )),
        "{detail}"
    );
    assert!(!detail.contains(&*w.root.to_string_lossy()), "{detail}");
    assert!(w.src.cfg.join("jobs").join(&w.job).is_dir());
    // Still marked: nothing here restarts the old copy or claims the session back; the
    // report says a copy is kept. Its work is kept in the moved ref too.
    assert_eq!(lock::moving_to(&w.sid).as_deref(), Some("mini-1"));
    assert!(lock::refuse_reply_if_stopped(&[&w.sid]).is_err());
    assert!(rec.kept);
    assert!(w
        .src
        .ctx
        .moves
        .progress()
        .iter()
        .any(|p| p.move_id == id && p.kept));
    assert!(rec
        .ref_name
        .clone()
        .unwrap()
        .starts_with("refs/pooltime/moved/"));
    // Kept past the time finished moves are forgotten.
    w.src.ctx.moves.prune(
        Duration::ZERO,
        std::time::SystemTime::now() + Duration::from_secs(60),
    );
    assert!(w.src.ctx.moves.get(&id).is_some());
    // The server's finish again only reports.
    source::finish(&w.src.ctx, &id).unwrap();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Done);
    assert_eq!(
        w.src
            .calls()
            .iter()
            .filter(|c| **c == format!("rm {}", w.job))
            .count(),
        3
    );
    // The owner removes the job by hand: the next sweep lets the session go and says so.
    w.src.ctx.moves.sweep_kept("laptop");
    assert!(w.src.ctx.moves.get(&id).unwrap().kept);
    std::fs::remove_dir_all(w.src.cfg.join("jobs").join(&w.job)).unwrap();
    w.src.ctx.moves.sweep_kept("laptop");
    let rec = w.src.ctx.moves.get(&id).unwrap();
    assert!(!rec.kept && rec.kept_job.is_none());
    assert_eq!(rec.detail.as_deref(), Some("old copy removed from laptop"));
    assert_eq!(lock::moving_to(&w.sid), None);
    assert!(!w.src.ctx.moves.progress().iter().any(|p| p.kept));
}

/// The move is done with the session's worktree still here, locked, and its job gone: the
/// session is not marked, and the row says `why` and how to remove the folder.
fn assert_only_folder_stays(w: &World, rec: &AgentMove, why: &str) {
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
    assert_eq!(
        rec.detail.as_deref(),
        Some(
            format!(
                "the session's old worktree stays on laptop: {why}; keep what you need of it, \
                 then remove it in the repo there (git worktree remove -f -f \
                 .claude/worktrees/feat)"
            )
            .as_str()
        )
    );
    assert!(!rec.kept && rec.kept_job.is_none());
    assert!(!w.src.cfg.join("jobs").join(&w.job).exists());
    assert!(w.src.calls().contains(&format!("rm {}", w.job)));
    assert_eq!(lock::moving_to(&w.sid), None);
    assert!(w.folder.join(".git").is_file());
    assert_eq!(
        git(&w.folder, &["branch", "--show-current"]),
        "worktree-feat"
    );
    let list = git(&w.repo, &["worktree", "list", "--porcelain"]);
    assert!(list.contains("\nlocked pooltime: "), "{list}");
}

#[tokio::test]
async fn a_worktree_changed_after_the_move_stays_without_its_job() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    write(&w.folder.join("later.txt"), "after the move\n");
    git(&w.folder, &["add", "later.txt"]);
    git(&w.folder, &["commit", "-qm", "after the move"]);
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_only_folder_stays(&w, &rec, "it changed after the move (its HEAD moved)");
    assert!(w.folder.join("later.txt").is_file());
    // The report the server reads carries the note, and holds nothing for an old copy.
    let p = w
        .src
        .ctx
        .moves
        .progress()
        .into_iter()
        .find(|p| p.move_id == id)
        .unwrap();
    assert_eq!((p.step, p.kept), (MoveStep::Done, false));
    assert_eq!(p.detail, rec.detail);
    // The moved work is kept all the same; no way back into a folder that went on.
    assert!(rec.ref_name.unwrap().starts_with("refs/pooltime/moved/"));
    assert_eq!(
        home::get(&w.src.ctx.state_dir, &w.sid, rec.profile.as_deref()),
        None
    );
}

/// The kept folder outlives a job that can't be removed at first: each try finds it locked.
#[tokio::test]
async fn a_worktree_that_stays_does_so_when_its_job_goes_only_later() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    write(&w.folder.join("target/notes.md"), "a note\n");
    w.uploaded().await;
    let id = w.move_id();
    std::fs::write(w.src.fake.join("fail-rm"), "").unwrap();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert!(rec.kept, "{:?}", rec.detail);
    let detail = rec.detail.unwrap();
    let stays = "the session's old worktree stays on laptop: it holds files the move did not carry";
    assert!(
        detail.contains(&format!("(claude rm {} on laptop); {stays}", w.job)),
        "{detail}"
    );
    // `claude rm` by hand, as the row says to: the folder is still safe.
    std::fs::remove_file(w.src.fake.join("fail-rm")).unwrap();
    w.src.ctx.profiles[0]
        .cli
        .remove_discarding(&w.job)
        .await
        .unwrap();
    assert!(!w.src.cfg.join("jobs").join(&w.job).exists());
    assert!(w.folder.join("target/notes.md").is_file());
    // And the row goes on saying where it is.
    w.src.ctx.moves.sweep_kept("laptop");
    let rec = w.src.rec(&id);
    assert!(!rec.kept);
    let detail = rec.detail.unwrap();
    assert!(
        detail.starts_with(&format!("old copy removed from laptop; {stays}")),
        "{detail}"
    );
    lock::clear_moving(&w.sid);
}

/// A worktree kept for its files is the session's again once it runs there, also when the agent
/// stopped between the start and the unlock; before that an abort leaves it locked.
#[tokio::test]
async fn a_session_back_in_its_kept_worktree_unlocks_it() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let top = w.tgt_repo.join(".claude/worktrees/feat");
    git(
        &w.tgt_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "worktree-feat",
            ".claude/worktrees/feat",
        ],
    );
    let head = git(&top, &["rev-parse", "HEAD"]);
    // A lock that names a process goes with it: replaced by one that lasts.
    let me = format!("claude session (pid {})", std::process::id());
    git(
        &w.tgt_repo,
        &["worktree", "lock", "--reason", &me, top.to_str().unwrap()],
    );
    super::git::lock_left(&top).unwrap();
    let locked =
        || git(&w.tgt_repo, &["worktree", "list", "--porcelain"]).contains("\nlocked pooltime: ");
    assert!(locked());
    // It alone keeps the folder from git's own remove.
    let t = top.to_str().unwrap();
    assert!(super::git_out(&w.tgt_repo, &["worktree", "remove", "--force", t]).is_err());
    home::put(
        &w.tgt.ctx.state_dir,
        &w.sid,
        home::HomeRecord {
            profile: None,
            home: git::Home {
                top: top.clone(),
                branch: Some("worktree-feat".into()),
                upstream: None,
                head: head.clone(),
                kept: head,
                index_tree: None,
                leave: Vec::new(),
            },
            left_at: std::time::SystemTime::now(),
        },
    )
    .unwrap();
    let rec = w.prepared().await;
    assert_eq!(
        rec.workdir.as_deref(),
        Some(top.as_path()),
        "{:?}",
        rec.detail
    );
    assert!(locked(), "unlocked before the session runs there");
    let id = w.move_id();
    let manifest = w.tgt.ctx.file(&id, "manifest.json");
    let kept = std::fs::read(&manifest).unwrap();
    target::go(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    assert!(!locked());
    // The agent stopped right after the start: the next one unlocks it.
    super::git::lock_left(&top).unwrap();
    let mut r = rec.clone();
    r.step = MoveStep::Resuming;
    w.tgt.ctx.moves.put(&r).unwrap();
    std::fs::write(&manifest, kept).unwrap();
    resume(&w.tgt.ctx);
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Running);
    assert!(!locked());
    lock::clear_moving(&w.sid);
}

/// Lock the session's worktree as Claude Code does, for process `pid`.
fn lock_as_claude(w: &World, pid: u32) {
    let why = format!("claude session feat (pid {pid} start Tue Dec 29 22:45:54 2026)");
    let top = w.folder.to_str().unwrap();
    git(&w.repo, &["worktree", "lock", "--reason", &why, top]);
}

/// Claude Code's lock outlives the session it stopped: the old copy goes all the same.
#[tokio::test]
async fn the_lock_of_the_stopped_session_does_not_keep_its_old_copy() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let mut ended = std::process::Command::new("true").spawn().unwrap();
    ended.wait().unwrap();
    lock_as_claude(&w, ended.id());
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(
        (rec.step, rec.kept, rec.detail),
        (MoveStep::Done, false, None)
    );
    assert!(!w.folder.exists());
    assert!(!w.src.cfg.join("jobs").join(&w.job).exists());
    assert_eq!(lock::moving_to(&w.sid), None);
}

/// A process that still runs keeps the worktree, and the row says so first, naming the machine.
#[tokio::test]
async fn a_worktree_a_process_still_uses_keeps_the_old_copy() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    lock_as_claude(&w, std::process::id());
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert!(rec.kept && w.folder.is_dir());
    let detail = rec.detail.unwrap();
    assert!(
        detail.starts_with(
            "old copy kept on laptop: a running process uses its worktree (claude session feat"
        ),
        "{detail}"
    );
    lock::clear_moving(&w.sid);
}

/// A lock somebody set by hand keeps the worktree.
#[tokio::test]
async fn a_lock_set_by_hand_keeps_the_old_copy() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let top = w.folder.to_str().unwrap();
    git(&w.repo, &["worktree", "lock", "--reason", "mine", top]);
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert!(rec.kept && w.folder.is_dir());
    let detail = rec.detail.unwrap();
    assert!(
        detail.starts_with(
            "old copy kept on laptop: its worktree is locked by hand (mine), unlock it first"
        ),
        "{detail}"
    );
    lock::clear_moving(&w.sid);
}

/// A lock of pooltime's left on a worktree that may go now doesn't keep it.
#[tokio::test]
async fn a_leftover_lock_does_not_keep_a_worktree_that_may_go() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    super::git::lock_left(&w.folder).unwrap();
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(
        (rec.step, rec.kept),
        (MoveStep::Done, false),
        "{:?}",
        rec.detail
    );
    assert!(!w.folder.exists());
}

#[tokio::test]
async fn go_after_a_restart_mid_resume_never_starts_twice() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let rec = w.prepared().await;
    let id = w.move_id();
    let wt = rec.workdir.clone().unwrap();
    // The resume ran, then the agent stopped before it kept `started_job`.
    let mut r = rec.clone();
    r.step = MoveStep::Resuming;
    r.resume_attempted = true;
    w.tgt.ctx.moves.put(&r).unwrap();
    write(
        &w.tgt.cfg.join("jobs").join(&w.job).join("state.json"),
        &json!({"sessionId": w.sid, "cwd": wt}).to_string(),
    );
    // Not undone meanwhile: it may be running.
    let err = abort(&w.tgt.ctx, &id).unwrap_err().to_string();
    assert!(err.contains("or is starting"), "{err}");
    assert!(wt.is_dir());
    // The agent's start carries on: the job is the session, running.
    resume(&w.tgt.ctx);
    let done = w.tgt.settle(&id).await;
    assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
    assert!(done.started_job);
    let calls = w.tgt.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("rm") || c.starts_with("--bg")),
        "{calls:?}"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn go_counts_a_started_job_when_the_resume_errs() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.prepared().await;
    let id = w.move_id();
    let ctx = with_env(&w.tgt, &[("FAKE_BG_FAIL", "1")]);
    target::go(&ctx, &id).unwrap();
    let rec = settle_ctx(&ctx, &id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    assert!(rec.started_job && rec.resume_attempted);
    // Sent again: no removal of the running job, no second start.
    target::go(&w.tgt.ctx, &id).unwrap();
    w.tgt.settle(&id).await;
    let calls = w.tgt.calls();
    assert!(!calls.iter().any(|c| c.starts_with("rm")), "{calls:?}");
    assert_eq!(calls.iter().filter(|c| c.starts_with("--bg")).count(), 1);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn files_the_target_cannot_get_back_keep_the_worktree_without_its_job() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    write(&w.folder.join(".pooltime/move"), "-notes/private/\n");
    write(&w.folder.join("notes/private/secret.md"), "mine\n");
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_only_folder_stays(
        &w,
        &rec,
        "it holds files the move did not carry (1: secrets, notes in build output, or what \
         .pooltime/move leaves)",
    );
    assert!(w.folder.join("notes/private/secret.md").is_file());
    // Nothing is copied aside any more.
    assert!(!w.src.ctx.file(&id, "left").exists());
    // As the session left it: a move back can return it there.
    let h = home::get(&w.src.ctx.state_dir, &w.sid, rec.profile.as_deref()).expect("a home record");
    assert_eq!(h.home.top, w.folder);
    // Back there, the folder is the session's own again: no longer locked.
    super::git::unlock_left(&h.home.top).unwrap();
    super::git::unlock_left(&h.home.top).unwrap();
    let list = git(&w.repo, &["worktree", "list", "--porcelain"]);
    assert!(!list.contains("locked"), "{list}");
}

/// A secret staged in `top` whose file is gone: only the index has it.
fn staged_only(top: &Path) {
    write(&top.join("db_password.txt"), "battery staple\n");
    git(top, &["add", "db_password.txt"]);
    std::fs::remove_file(top.join("db_password.txt")).unwrap();
}

/// `top` as a session left it at `head` with [`staged_only`], recorded as its home.
fn home_with_staged(m: &Machine, sid: &str, top: &Path, branch: &str) {
    let head = git(top, &["rev-parse", "HEAD"]);
    home::put(
        &m.ctx.state_dir,
        sid,
        home::HomeRecord {
            profile: None,
            home: git::Home {
                top: top.to_path_buf(),
                branch: Some(branch.into()),
                upstream: None,
                head: head.clone(),
                kept: head,
                index_tree: Some(git(top, &["write-tree"])),
                leave: Vec::new(),
            },
            left_at: std::time::SystemTime::now(),
        },
    )
    .unwrap();
}

#[tokio::test]
async fn a_secret_only_the_index_has_keeps_its_checkout_which_is_no_home() {
    for in_worktree in [true, false] {
        let w = World::new(in_worktree, false, Duration::from_secs(20)).await;
        let top = if in_worktree { &w.folder } else { &w.repo };
        staged_only(top);
        // An older record of the same checkout can't be used either.
        let branch = git(top, &["branch", "--show-current"]);
        home_with_staged(&w.src, &w.sid, top, &branch);
        let up = w.uploaded().await;
        assert!(up.skipped.iter().any(|s| s.path == "db_password.txt"));
        let id = w.move_id();
        source::finish(&w.src.ctx, &id).unwrap();
        let rec = w.src.settle(&id).await;
        if in_worktree {
            assert_only_folder_stays(
                &w,
                &rec,
                "it holds files the move did not carry (1: secrets, notes in build output, or \
                 what .pooltime/move leaves), one of them only staged, where ls doesn't show it \
                 (git diff --cached --name-only does)",
            );
        }
        assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
        assert_eq!(git(top, &["show", ":db_password.txt"]), "battery staple");
        let kept = home::get(&w.src.ctx.state_dir, &w.sid, rec.profile.as_deref());
        assert_eq!(kept, None, "worktree: {in_worktree}");
    }
}

#[tokio::test]
async fn a_move_back_leaves_an_index_that_alone_has_a_file() {
    // (from a worktree, with a record of the checkout as a home)
    for (in_worktree, record) in [(true, true), (false, true), (false, false)] {
        let w = World::new(in_worktree, false, Duration::from_secs(20)).await;
        let (top, branch) = if in_worktree {
            let top = w.tgt_repo.join(".claude/worktrees/feat");
            let t = top.to_str().unwrap();
            git(
                &w.tgt_repo,
                &["worktree", "add", "-q", "-b", "worktree-feat", t],
            );
            (top, "worktree-feat")
        } else {
            (w.tgt_repo.clone(), "main")
        };
        staged_only(&top);
        if record {
            home_with_staged(&w.tgt, &w.sid, &top, branch);
        }
        let head = git(&top, &["rev-parse", "HEAD"]);
        let rec = w.prepared().await;
        let case = format!("worktree: {in_worktree}, record: {record}");
        assert_ne!(rec.workdir.as_deref(), Some(top.as_path()), "{case}");
        assert_eq!(git(&top, &["show", ":db_password.txt"]), "battery staple");
        assert_eq!(git(&top, &["rev-parse", "HEAD"]), head, "{case}");
        lock::clear_moving(&w.sid);
    }
}

#[tokio::test]
async fn a_note_in_build_output_keeps_the_worktree_never_lost_with_it() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    write(
        &w.folder.join("target/notes.md"),
        "a note in build output\n",
    );
    w.uploaded().await;
    let id = w.move_id();
    assert!(w
        .src
        .rec(&id)
        .skipped
        .iter()
        .any(|s| s.path == "target/notes.md"));
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_only_folder_stays(
        &w,
        &rec,
        "it holds files the move did not carry (1: secrets, notes in build output, or what \
         .pooltime/move leaves)",
    );
    assert!(w.folder.join("target/notes.md").is_file());
}

#[tokio::test]
async fn a_move_an_older_version_packed_keeps_its_worktree_at_cleanup() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    // The list as the version with `.left/` wrote it, which this one can't trust.
    std::fs::write(
        w.src.ctx.file(&id, "carried"),
        r#"{"at":{"secs_since_epoch":1,"nanos_since_epoch":0},"files":["notes/plan.md"],"keep":["target/notes.md"]}"#,
    )
    .unwrap();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_only_folder_stays(
        &w,
        &rec,
        "an older pooltime made the move, so what it left there is not known",
    );
    // What may not go in a commit is not known either: no way back into it.
    assert_eq!(
        home::get(&w.src.ctx.state_dir, &w.sid, rec.profile.as_deref()),
        None
    );
    assert!(w.folder.join("notes/plan.md").is_file());
}

#[tokio::test]
async fn a_verified_worktree_goes_whole_with_nothing_kept_aside() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // A big file goes along (no caps), build output goes with the worktree.
    std::fs::write(w.folder.join("notes/recording.bin"), vec![7u8; 6 << 20]).unwrap();
    let rec = w.uploaded().await;
    assert!(rec.skipped.is_empty(), "{:?}", rec.skipped);
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
    assert!(!w.folder.exists());
    assert!(!rec.kept);
    assert!(!w.src.ctx.file(&id, "left").exists());
    assert_eq!(rec.detail, None);
    assert!(!w.src.ctx.file(&id, "carried").exists());
}

#[tokio::test]
async fn old_source_cleanup_never_touches_the_session_that_came_back() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    assert_eq!(lock::moving_to(&w.sid).as_deref(), Some("mini-1"));
    // The session moved back here with a newer move (an older server let it) and runs here.
    let mut back = AgentMove::new("mbackbackbackback1", &w.sid, MoveSide::Target, "mini-1");
    back.step = MoveStep::Resuming;
    back.resume_attempted = true;
    w.src.ctx.moves.put(&back).unwrap();
    // It is not marked as moving away any more.
    assert_eq!(lock::moving_to(&w.sid), None);
    assert!(w.src.ctx.moves.came_back(&id));
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
    assert_eq!(rec.detail.as_deref(), Some(source::CAME_BACK));
    let calls = w.src.calls();
    assert!(!calls.iter().any(|c| c.starts_with("rm")), "{calls:?}");
    assert!(w.folder.is_dir());
    assert!(w.src.cfg.join("jobs").join(&w.job).is_dir());
    assert_eq!(lock::moving_to(&w.sid), None);
}

#[tokio::test]
async fn restart_mid_apply_redoes_it() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let up = w.uploaded().await;
    let id = w.move_id();
    // The agent stopped while the worktree was made: it is there, without the work.
    let wt = w
        .tgt_repo
        .join(".claude/worktrees")
        .join(format!("moved-{}", w.job));
    let head = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    git(
        &w.tgt_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "worktree-feat",
            wt.to_str().unwrap(),
            &head,
        ],
    );
    let mut rec = AgentMove::new(&id, &w.sid, MoveSide::Target, "laptop");
    rec.step = MoveStep::Unpacking;
    rec.job_id = Some(w.job.clone());
    rec.workdir = Some(wt.clone());
    rec.branches_before = vec!["main".into()];
    w.tgt.ctx.moves.put(&rec).unwrap();
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.unwrap())).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert!(rec.applied);
    assert_eq!(rec.workdir.as_deref(), Some(wt.as_path()));
    // Made again whole: the work is there, on the session's branch, made by the move.
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert!(wt.join("src/lib.rs").is_file());
    assert_eq!(rec.ref_name.as_deref(), Some("worktree-feat"));
    assert!(rec.created_branch);
    assert!(rec.branches_before.is_empty());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn mid_rebase_is_refused_before_anything_stops() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    let rebase = git(
        &w.folder,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "rebase-merge",
        ],
    );
    std::fs::create_dir_all(&rebase).unwrap();
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let err = rec.error.unwrap();
    assert!(err.contains("in the middle of a rebase"), "{err}");
    assert!(err.contains("left as it was"), "{err}");
    // Not told to wind down, not stopped, not marked.
    let calls = w.src.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("respawn") || c.starts_with("stop")),
        "{calls:?}"
    );
    assert_eq!(lock::moving_to(&w.sid), None);
}

#[tokio::test]
async fn go_after_a_resume_counts_a_job_without_its_folder_yet() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let rec = w.prepared().await;
    let id = w.move_id();
    // The resume ran and made the job; Claude Code had not written its state yet.
    let mut r = rec.clone();
    r.step = MoveStep::Resuming;
    r.resume_attempted = true;
    w.tgt.ctx.moves.put(&r).unwrap();
    std::fs::create_dir_all(w.tgt.cfg.join("jobs").join(&w.job)).unwrap();
    resume(&w.tgt.ctx);
    let done = w.tgt.settle(&id).await;
    assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
    let calls = w.tgt.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("rm") || c.starts_with("--bg")),
        "{calls:?}"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_nested_checkout_outside_build_output_refuses_the_move_up_front() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // An ignored clone inside the session's worktree, with work of its own.
    let inner = w.folder.join("notes/lib");
    std::fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    write(&inner.join("wip.txt"), "not pushed anywhere\n");
    w.start(true);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(
        rec.error
            .as_deref()
            .is_some_and(|e| e.contains("holds 1 other checkout")
                && e.ends_with("the session was left as it was")),
        "{:?}",
        rec.error
    );
    // Never stopped, nothing removed.
    let calls = w.src.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("stop") || c.starts_with("rm")),
        "{calls:?}"
    );
    assert!(inner.join("wip.txt").is_file());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_whole_tree_move_keeps_a_worktree_with_a_checkout_in_its_build_output() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // A checkout in ignored build output: the move goes, but the worktree (and the checkout's
    // unpushed work) stays.
    let inner = w.folder.join("target/dep");
    std::fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    write(&inner.join("wip.txt"), "not pushed anywhere\n");
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_only_folder_stays(&w, &rec, "it holds another checkout (1)");
    assert!(inner.join("wip.txt").is_file());
}

#[tokio::test]
async fn a_whole_tree_move_removes_a_worktree_whose_build_output_holds_a_clean_dependency() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // A dependency checked out in build output, clean and on its remote.
    let dep = w.folder.join("target/dep");
    git(
        &w.root,
        &[
            "clone",
            "-q",
            w.root.join("origin.git").to_str().unwrap(),
            dep.to_str().unwrap(),
        ],
    );
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
    assert!(!rec.kept, "{:?}", rec.detail);
    assert!(!w.folder.exists());
    lock::clear_moving(&w.sid);
}

/// An assistant row calling tool `name` (use id `id`) with `input`.
fn tool_use(name: &str, id: &str, input: serde_json::Value) -> serde_json::Value {
    json!({"type": "assistant", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "name": name, "id": id, "input": input}
    ]}})
}

/// The user row with tool use `id`'s result `text` (and `toolUseResult`).
fn tool_result(id: &str, text: &str, result: serde_json::Value) -> serde_json::Value {
    json!({"type": "user", "toolUseResult": result, "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": id, "content": text}
    ]}})
}

/// Put the pack at `file` in the stub server as a finished upload of `w`'s move.
async fn upload(w: &World, file: &Path) -> PackRef {
    use sha2::Digest;
    let bytes = std::fs::read(file).unwrap();
    let sha256 = hex::encode(sha2::Sha256::digest(&bytes));
    let mut s = w.store.lock().unwrap();
    let id = format!("u{:031}", s.uploads.len() + 1);
    let chunks = bytes
        .chunks(CHUNK as usize)
        .enumerate()
        .map(|(i, c)| (u32::try_from(i).unwrap(), c.to_vec()))
        .collect();
    s.uploads.insert(
        id.clone(),
        Up {
            move_id: w.move_id(),
            size: bytes.len() as u64,
            sha256: sha256.clone(),
            chunks,
            complete: true,
        },
    );
    PackRef {
        upload_id: id,
        size: bytes.len() as u64,
        sha256,
    }
}

/// The manifest the target kept for move `id`.
fn target_manifest(m: &Machine, id: &str) -> pack::Manifest {
    serde_json::from_slice(&std::fs::read(m.ctx.file(id, "manifest.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn a_reply_racing_the_stop_never_restarts_the_session() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let id = w.move_id();
    let cli = w.src.ctx.profiles[0].cli.clone();
    let key = cli.canonical_id(&w.sid).await;
    // Something holds the session's turn (a rewind's restart, say) while a reply comes: the
    // reply passes its first check (the session is not moving yet) and waits its turn.
    let held = lock::take(&key).unwrap();
    let (c, sid) = (cli.clone(), w.sid.clone());
    let reply = tokio::spawn(async move { c.reply_session(&sid, "carry on").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!reply.is_finished());
    // The move starts and comes to the stop, which waits its turn behind the reply.
    w.start(true);
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while w.src.rec(&id).step != MoveStep::Stopping {
        assert!(std::time::Instant::now() < until, "never came to the stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!w.src.calls().iter().any(|c| c.starts_with("stop")));
    drop(held);
    // The reply's turn comes first: it sees the session stopped for the move, and is refused.
    let err = reply.await.unwrap().unwrap_err().to_string();
    assert!(err.contains("stopped while it moves to mini-1"), "{err}");
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    let calls = w.src.calls();
    assert!(calls.iter().any(|c| c.starts_with("stop")), "{calls:?}");
    assert!(!calls.iter().any(|c| c.starts_with("respawn")), "{calls:?}");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_session_running_again_before_upload_fails_the_move() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.store.lock().unwrap().unstop_on_pack = Some(w.src.fake.join("stopped"));
    w.start(true);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let err = rec.error.unwrap();
    assert!(
        err.contains("the session started again during the move"),
        "{err}"
    );
    assert!(err.contains("the session runs again here"), "{err}");
    // Left running as it is: not started a second time.
    let calls = w.src.calls();
    assert!(!calls.iter().any(|c| c.starts_with("respawn")), "{calls:?}");
    assert!(!w.src.fake.join("stopped").exists());
    assert!(!rec.respawned);
    assert_eq!(lock::moving_to(&w.sid), None);
}

#[tokio::test]
async fn cleanup_stops_a_source_copy_that_started_again() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    // Started again here after the commit (by hand, say): a second copy.
    std::fs::remove_file(w.src.fake.join("stopped")).unwrap();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    let detail = rec.detail.clone().unwrap_or_default();
    assert!(
        detail
            .contains("the session started again on laptop after it moved; that copy was stopped"),
        "{detail}"
    );
    let calls = w.src.calls();
    let stops = calls.iter().filter(|c| c.starts_with("stop")).count();
    assert_eq!(stops, 2, "{calls:?}");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn in_flight_is_captured_before_the_wind_down() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    // A dev server runs in the background; told to wind down, the session stops it.
    w.append(&[
        tool_use(
            "Bash",
            "b1",
            json!({"command": "npm run dev", "run_in_background": true}),
        ),
        tool_result(
            "b1",
            "Command running in background with ID: bash_1",
            json!({"backgroundTaskId": "bash_1"}),
        ),
    ]);
    w.will_answer_with(
        &[tool_use("KillShell", "k1", json!({"shell_id": "bash_1"}))],
        "Handover: stopped the dev server on :3000",
    );
    w.start(false);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    let snap = rec.snapshot.clone().unwrap();
    assert_eq!(snap.in_flight.len(), 1);
    assert_eq!(snap.in_flight[0].what, "npm run dev");
    // After the wind-down nothing runs, but the pack says what did before it.
    assert!(conversation::in_flight(&w.transcript()).is_empty());
    target::unpack(&w.tgt.ctx, w.unpack_cmd(rec.pack.unwrap())).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Prepared);
    let m = target_manifest(&w.tgt, &id);
    assert_eq!(m.in_flight.len(), 1);
    assert_eq!(m.in_flight[0].what, "npm run dev");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn crons_cancelled_during_wind_down_are_listed() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.append(&[
        tool_use(
            "CronCreate",
            "cc1",
            json!({"cron": "*/5 * * * *", "prompt": "check CI", "recurring": true}),
        ),
        tool_result(
            "cc1",
            "Scheduled recurring job 8570e969 (every 5 minutes)",
            json!({"id": "8570e969"}),
        ),
        tool_use(
            "CronCreate",
            "cc2",
            json!({"cron": "0 * * * *", "prompt": "tidy up", "recurring": true}),
        ),
        tool_result(
            "cc2",
            "Scheduled recurring job 6a7b8c9d (hourly)",
            json!({"id": "6a7b8c9d"}),
        ),
    ]);
    // Told to wind down, it cancels one of them anyway.
    w.will_answer_with(
        &[
            tool_use("CronDelete", "cd1", json!({"id": "8570e969"})),
            tool_result("cd1", "Cancelled job 8570e969.", json!({"id": "8570e969"})),
        ],
        "Handover: nothing running",
    );
    w.start(false);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    target::unpack(&w.tgt.ctx, w.unpack_cmd(rec.pack.unwrap())).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Prepared);
    let m = target_manifest(&w.tgt, &id);
    let ids = |v: &[crate::fleet::claude::activity::LiveCron]| -> Vec<String> {
        v.iter().filter_map(|c| c.id.clone()).collect()
    };
    assert_eq!(ids(&m.session_crons), ["6a7b8c9d"]);
    assert_eq!(ids(&m.extra.cancelled_crons), ["8570e969"]);
    // The resume note asks for it back; the check counts it among the expected.
    let ctx = with_env(&w.tgt, &[("FAKE_CRON", "1")]);
    target::go(&ctx, &id).unwrap();
    let done = settle_ctx(&ctx, &id).await;
    assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
    let calls = w.tgt.calls();
    let resume = &calls[index_of(&calls, "--bg --resume")];
    assert!(
        resume.contains("You cancelled these schedules while winding down; re-create them with CronCreate: `*/5 * * * *` check CI."),
        "{resume}"
    );
    assert!(
        resume.contains("Your schedules should re-arm: `0 * * * *` tidy up;"),
        "{resume}"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_failed_move_after_wind_down_tells_the_session() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.store.lock().unwrap().refuse_pack = true;
    w.will_answer("Handover: dev server on :3000");
    w.start(false);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(rec.wind_down_sent);
    // Told, through the reply path (queued, since the fake has no background service).
    let state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(
        state.contains("The move to mini-1 was cancelled (")
            && state.contains("You are still on laptop in the same folder"),
        "{state}"
    );
    assert_eq!(lock::moving_to(&w.sid), None);

    // Forced (never told to wind down): nothing said.
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.store.lock().unwrap().refuse_pack = true;
    w.start(true);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(!state.contains("was cancelled"), "{state}");
}

/// A failure says what failed in the words of the command that did (`claude stop` said it on
/// stdout): the move's record, which the server sees, without the path; the session's own note
/// with it.
#[tokio::test]
async fn a_failure_note_says_what_failed_and_only_the_session_sees_paths() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    std::fs::write(w.src.fake.join("fail-stop"), "").unwrap();
    w.will_answer("Handover: nothing running");
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let error = rec.error.unwrap();
    assert!(
        error.starts_with("stopping failed: stopping the session: claude stop ")
            && error.contains(&format!(
                "Error: could not stop {}: socket <path> is gone",
                w.job
            )),
        "{error}"
    );
    assert!(!error.contains(&*w.root.to_string_lossy()), "{error}");
    let state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    let sock = w.src.fake.join("sock");
    assert!(
        state.contains("The move to mini-1 was cancelled (")
            && state.contains(&*sock.to_string_lossy()),
        "{state}"
    );
}

#[tokio::test]
async fn an_aborted_move_after_wind_down_tells_the_session() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.will_answer("Handover: dev server on :3000");
    w.start(false);
    let id = w.move_id();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Uploaded);
    abort(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Aborted);
    let state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(
        state.contains("The move to mini-1 was cancelled (it was aborted)"),
        "{state}"
    );
}

#[tokio::test]
async fn a_move_the_server_gave_up_tells_the_session_why() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.will_answer("Handover: nothing running");
    w.start(false);
    let id = w.move_id();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Uploaded);
    let why = "unpacking failed on mini-1: git fetch failed: couldn't find remote ref HEAD";
    super::abort_because(&w.src.ctx, &id, Some(why)).unwrap();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Aborted);
    let state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(
        state.contains("The move to mini-1 was cancelled (unpacking failed on mini-1"),
        "{state}"
    );
}

#[tokio::test]
async fn restart_in_wind_down_does_not_resend_the_message() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let id = w.move_id();
    // The agent sent the message, then restarted; the session has answered since.
    let mark = std::fs::metadata(w.transcript()).unwrap().len();
    let mut rec = AgentMove::new(&id, &w.sid, MoveSide::Source, "mini-1");
    rec.profile = Some("default".into());
    rec.step = MoveStep::WindingDown;
    rec.wind_down_sent = true;
    rec.wind_down_mark = mark;
    rec.git = w.git_plan();
    w.src.ctx.moves.put(&rec).unwrap();
    w.append(&[
        json!({"type": "user", "message": {"role": "user", "content": source::WIND_DOWN}}),
        json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "Handover: all stopped"}]}}),
    ]);
    resume(&w.src.ctx);
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    assert_eq!(rec.handover.as_deref(), Some("Handover: all stopped"));
    // Not told a second time: no reply (whose restart is the fake's `respawn`), no queued text.
    let calls = w.src.calls();
    assert!(!calls.iter().any(|c| c.starts_with("respawn")), "{calls:?}");
    let state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(!state.contains("about to move"), "{state}");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn transfer_retries_through_a_short_outage() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // More failures in a row than the old five tries, on the way up and down.
    w.store.lock().unwrap().fail_puts = 7;
    let up = w.uploaded().await;
    {
        let s = w.store.lock().unwrap();
        let u = &s.uploads[&up.pack.as_ref().unwrap().upload_id];
        assert!(u.complete);
        assert_eq!(s.puts.len() as u32, u.count() + 7);
    }
    w.store.lock().unwrap().fail_gets = 7;
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.unwrap())).unwrap();
    let rec = w.tgt.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert_eq!(w.store.lock().unwrap().gets, 8);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn upload_detail_reports_percent() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // Big enough for a few chunks.
    std::fs::write(w.folder.join("notes/data.bin"), vec![3u8; 4000]).unwrap();
    let (moves, id) = (w.src.ctx.moves.clone(), w.move_id());
    w.store.lock().unwrap().peek = Some(Box::new(move || moves.get(&id).and_then(|r| r.detail)));
    w.uploaded().await;
    let seen = w.store.lock().unwrap().seen.clone();
    let pct: Vec<&String> = seen
        .iter()
        .filter(|d| d.starts_with("uploading "))
        .collect();
    assert!(
        pct.iter()
            .any(|d| d.contains("% (") && d.ends_with(" MiB)")),
        "{seen:?}"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_main_checkout_session_s_crons_are_held_and_put_back() {
    let tasks =
        |w: &World| std::fs::read_to_string(w.folder.join(".claude/scheduled_tasks.json")).unwrap();
    // While it moves no session left in the owner's checkout runs them; the target has them.
    let w = World::new(false, false, Duration::from_secs(20)).await;
    let rec = w.prepared().await;
    assert_eq!(rec.step, MoveStep::Prepared);
    let src = w.src.rec(&w.move_id());
    assert_eq!(src.held_crons.len(), 1);
    let t = tasks(&w);
    assert!(!t.contains("\"c1\"") && t.contains("\"c2\""), "{t}");
    let wt = rec.workdir.unwrap();
    let moved = std::fs::read_to_string(wt.join(".claude/scheduled_tasks.json")).unwrap();
    assert!(moved.contains("\"c1\""), "{moved}");
    // An abort puts them back.
    abort(&w.tgt.ctx, &w.move_id()).unwrap();
    w.tgt.settle(&w.move_id()).await;
    abort(&w.src.ctx, &w.move_id()).unwrap();
    assert_eq!(w.src.settle(&w.move_id()).await.step, MoveStep::Aborted);
    let t = tasks(&w);
    assert!(t.contains("\"c1\"") && t.contains("\"c2\""), "{t}");

    // So does a failure after the stop.
    let w = World::new(false, false, Duration::from_secs(20)).await;
    w.store.lock().unwrap().refuse_pack = true;
    w.start(true);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(rec.held_crons.is_empty());
    let t = tasks(&w);
    assert!(t.contains("\"c1\"") && t.contains("\"c2\""), "{t}");

    // A session in a worktree Claude Code made: left in its file until the cleanup.
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let rec = w.uploaded().await;
    assert!(rec.held_crons.is_empty());
    assert!(tasks(&w).contains("\"c1\""));
    lock::clear_moving(&w.sid);
}

/// Pinned by pooltime itself, to keep its process while it waited.
#[tokio::test]
async fn a_pin_of_pooltimes_own_does_not_follow_the_session() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let jobs = w.src.cfg.join("jobs");
    std::fs::write(jobs.join("pins.json"), format!("[\"{}\"]", w.job)).unwrap();
    std::fs::write(jobs.join(&w.job).join("pooltime-kept"), "").unwrap();
    w.prepared().await;
    assert!(!target_manifest(&w.tgt, &w.move_id()).extra.pinned);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn pins_colour_and_order_follow_the_session() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let jobs = w.src.cfg.join("jobs");
    std::fs::write(jobs.join("pins.json"), format!("[\"{}\"]", w.job)).unwrap();
    std::fs::write(jobs.join(&w.job).join("stateOrder"), "1797000000123").unwrap();
    let state = jobs.join(&w.job).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    v["color"] = json!("green");
    std::fs::write(&state, v.to_string()).unwrap();
    w.prepared().await;
    let id = w.move_id();
    let m = target_manifest(&w.tgt, &id);
    assert!(m.extra.pinned);
    assert_eq!(m.extra.color.as_deref(), Some("green"));
    assert_eq!(m.extra.order, Some(1797000000123));
    target::go(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Running);
    let cfg = &w.tgt.cfg;
    assert!(crate::fleet::claude::pins::read(cfg).contains(&w.job));
    assert_eq!(
        crate::fleet::claude::state::read(cfg, &w.job)
            .and_then(|s| s.color)
            .as_deref(),
        Some("green")
    );
    assert_eq!(
        crate::fleet::claude::state::read_order(cfg, &w.job),
        Some(1797000000123)
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_round_trip_keeps_the_branch_and_an_abort_moves_it_back() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // The target has the session's branch from an earlier move away from it: behind, and
    // checked out nowhere.
    let base = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    git(&w.tgt_repo, &["branch", "worktree-feat", &base]);
    let rec = w.prepared().await;
    assert_eq!(rec.ref_name.as_deref(), Some("worktree-feat"));
    assert!(!rec.created_branch);
    assert_eq!(rec.ff_from.as_deref(), Some(base.as_str()));
    let head = rec.ff_to.clone().unwrap();
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "worktree-feat"]), head);
    // Aborted before it started: the branch goes back where it was.
    abort(&w.tgt.ctx, &w.move_id()).unwrap();
    assert_eq!(w.tgt.settle(&w.move_id()).await.step, MoveStep::Aborted);
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "worktree-feat"]), base);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_wind_down_queued_mid_turn_is_recognised() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.will_answer_queued("Handover: CI watch on run 123");
    w.start(false);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    assert_eq!(
        rec.handover.as_deref(),
        Some("Handover: CI watch on run 123")
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn cancelled_crons_alone_are_not_waited_for() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.prepared().await;
    let id = w.move_id();
    let mpath = w.tgt.ctx.file(&id, "manifest.json");
    let mut m = target_manifest(&w.tgt, &id);
    m.session_crons.clear();
    m.extra.cancelled_crons = vec![crate::fleet::claude::activity::LiveCron {
        id: Some("8570e969".into()),
        cron: "*/5 * * * *".into(),
        prompt: "check CI".into(),
        recurring: true,
        durable: false,
    }];
    std::fs::write(&mpath, serde_json::to_vec(&m).unwrap()).unwrap();
    target::go(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    // Asked for in the note only: no flag, no second message.
    assert_eq!(rec.detail, None);
    let calls = w.tgt.calls();
    let resume = &calls[index_of(&calls, "--bg --resume")];
    assert!(resume.contains("You cancelled these schedules"), "{resume}");
    assert!(!calls.iter().any(|c| c.starts_with("respawn")), "{calls:?}");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_move_waits_for_a_reply_restart_in_flight() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let id = w.move_id();
    let key = w.src.ctx.profiles[0].cli.canonical_id(&w.sid).await;
    // A reply's restart of the session goes on in the background.
    let restart = lock::restarting(&key);
    w.start(true);
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while w.src.rec(&id).step != MoveStep::Stopping {
        assert!(std::time::Instant::now() < until, "never came to the stop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!w.src.calls().iter().any(|c| c.starts_with("stop")));
    drop(restart);
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    assert!(w.src.calls().iter().any(|c| c.starts_with("stop")));
    lock::clear_moving(&w.sid);

    // One that never ends: the move gives up, saying why.
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let key = w.src.ctx.profiles[0].cli.canonical_id(&w.sid).await;
    let _stuck = lock::restarting(&key);
    w.start(true);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    let err = rec.error.unwrap();
    assert!(
        err.contains("the session is still restarting; try again"),
        "{err}"
    );
    assert!(!w.src.calls().iter().any(|c| c.starts_with("stop")));
}

#[tokio::test]
async fn leaving_a_main_checkout_remembers_it_as_home() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    let up = w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Done);
    let h = home::get(&w.src.ctx.state_dir, &w.sid, up.profile.as_deref()).expect("a home record");
    let code = up.code.unwrap();
    assert_eq!(h.home.top, w.repo);
    assert_eq!(h.home.branch.as_deref(), Some("main"));
    assert_eq!(h.home.head, code.head);
    // Its work tree as left (the moved schedule gone), kept at a ref so it stays.
    assert_eq!(
        h.home.kept,
        git(
            &w.repo,
            &["rev-parse", &format!("refs/pooltime/home/{}", w.sid)]
        )
    );
    assert!(h.home.index_tree.is_some());

    // A session that left a worktree Claude Code made (removed with it) has no home.
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let up = w.uploaded().await;
    source::finish(&w.src.ctx, &w.move_id()).unwrap();
    assert_eq!(w.src.settle(&w.move_id()).await.step, MoveStep::Done);
    assert_eq!(
        home::get(&w.src.ctx.state_dir, &w.sid, up.profile.as_deref()),
        None
    );
}

#[tokio::test]
async fn a_session_goes_home_to_the_checkout_it_left_and_an_abort_restores_it() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    // The mini's main checkout as the session left it there before: clean, at origin/main.
    let head = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    write(&w.tgt_repo.join("notes/plan.md"), "an older plan\n");
    write(&w.tgt_repo.join("notes/written.md"), "the owner's edit\n");
    home::put(
        &w.tgt.ctx.state_dir,
        &w.sid,
        home::HomeRecord {
            profile: None,
            home: git::Home {
                top: w.tgt_repo.clone(),
                branch: Some("main".into()),
                upstream: Some("origin/main".into()),
                head: head.clone(),
                kept: head.clone(),
                index_tree: None,
                leave: Vec::new(),
            },
            left_at: std::time::SystemTime::now(),
        },
    )
    .unwrap();
    // Another session running in the checkout (one that changed nothing) doesn't keep it away.
    std::fs::write(
        w.tgt.fake.join("agents.json"),
        json!([{"id": "0ther000", "sessionId": "0ther000-0000-4000-8000-000000000000",
                "name": "relay", "cwd": w.tgt_repo, "kind": "background", "state": "working",
                "pid": 5151, "status": "busy"}])
        .to_string(),
    )
    .unwrap();
    let rec = w.prepared().await;
    assert!(rec.home.is_some(), "{:?}", rec.detail);
    assert_eq!(rec.workdir.as_deref(), Some(w.tgt_repo.as_path()));
    assert_eq!(rec.ref_name.as_deref(), Some("main"));
    let read = |rel: &str| std::fs::read_to_string(w.tgt_repo.join(rel)).ok();
    assert_eq!(
        git(&w.tgt_repo, &["rev-parse", "HEAD"]),
        git(&w.repo, &["rev-parse", "HEAD"]),
        "main fast-forwarded to the session's commit"
    );
    assert_eq!(read("README.md").as_deref(), Some("hello, moved\n"));
    assert_eq!(read("new.txt").as_deref(), Some("untracked\n"));
    // The whole work tree comes over what was there (the old copies kept for an abort).
    assert_eq!(read("notes/plan.md").as_deref(), Some("the plan\n"));
    assert_eq!(
        read("notes/written.md").as_deref(),
        Some("the session wrote this\n")
    );
    assert!(
        !w.tgt_repo.join(".claude/worktrees").exists(),
        "no new worktree"
    );

    // An abort before the start puts the checkout back as it was left.
    let id = w.move_id();
    abort(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Aborted);
    assert!(w.tgt_repo.join(".git").is_dir(), "the main checkout stays");
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(read("README.md").as_deref(), Some("hello\n"));
    assert_eq!(read("new.txt"), None);
    assert_eq!(read("notes/plan.md").as_deref(), Some("an older plan\n"));
    assert_eq!(
        read("notes/written.md").as_deref(),
        Some("the owner's edit\n")
    );
    assert_eq!(git(&w.tgt_repo, &["status", "--porcelain"]), "");
    assert_eq!(
        git(&w.tgt_repo, &["for-each-ref", "refs/pooltime/incoming/"]),
        ""
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_session_from_a_main_checkout_goes_into_the_targets_clean_main_checkout() {
    // No home record: the mini's main checkout is just clean, on main, at origin/main.
    let w = World::new(false, false, Duration::from_secs(20)).await;
    let head = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    let rec = w.prepared().await;
    assert!(rec.adopted, "{:?}", rec.detail);
    assert_eq!(rec.workdir.as_deref(), Some(w.tgt_repo.as_path()));
    assert_eq!(rec.ref_name.as_deref(), Some("main"), "same branch name");
    let read = |rel: &str| std::fs::read_to_string(w.tgt_repo.join(rel)).ok();
    assert_eq!(read("README.md").as_deref(), Some("hello, moved\n"));
    assert!(
        !w.tgt_repo.join(".claude/worktrees").exists(),
        "no new worktree"
    );
    // An abort before the start puts it back as it was found.
    let id = w.move_id();
    abort(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Aborted);
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(read("README.md").as_deref(), Some("hello\n"));
    assert_eq!(git(&w.tgt_repo, &["status", "--porcelain"]), "");
    lock::clear_moving(&w.sid);
}

/// The session's `main` on the laptop tracks `origin/main`.
fn track_origin(w: &World) {
    git(
        &w.repo,
        &["branch", "-q", "--set-upstream-to=origin/main", "main"],
    );
}

/// The mini's main checkout fast-forwarded to the session's commit, then (with `more`) one
/// commit of its own on top. Returns the main checkout's HEAD.
fn mini_main_at_the_sessions_commit(w: &World, more: bool) -> String {
    let theirs = git(&w.folder, &["rev-parse", "HEAD"]);
    git(
        &w.tgt_repo,
        &["fetch", "-q", &w.folder.display().to_string(), &theirs],
    );
    git(&w.tgt_repo, &["merge", "-q", "--ff-only", &theirs]);
    if more {
        write(&w.tgt_repo.join("later.txt"), "newer\n");
        git(&w.tgt_repo, &["add", "later.txt"]);
        git(&w.tgt_repo, &["commit", "-qm", "newer on the mini"]);
    }
    git(&w.tgt_repo, &["rev-parse", "HEAD"])
}

/// The session went beside the mini's main checkout (left as it was, at `main_head`, README as
/// `readme`), in `.claude/worktrees/<folder>` on branch `branch` at its commit, tracking
/// `origin/main`, with its work unstaged.
fn assert_aside(
    w: &World,
    rec: &AgentMove,
    why: git::MainAside,
    folder: &str,
    branch: &str,
    main_head: &str,
    readme: &str,
) {
    assert!(!rec.adopted);
    assert!(rec.home.is_none());
    assert_eq!(rec.main_aside, Some(why));
    let wt = rec.workdir.clone().unwrap();
    assert_eq!(wt, w.tgt_repo.join(".claude/worktrees").join(folder));
    assert_eq!(rec.ref_name.as_deref(), Some(branch));
    assert_eq!(git(&wt, &["symbolic-ref", "--short", "HEAD"]), branch);
    assert_eq!(
        git(&wt, &["rev-parse", "HEAD"]),
        git(&w.folder, &["rev-parse", "HEAD"]),
        "at the session's commit"
    );
    assert_eq!(
        git(&wt, &["rev-parse", "--abbrev-ref", "@{u}"]),
        "origin/main",
        "upstream kept"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert_eq!(git(&wt, &["diff", "--cached", "--name-only"]), "");
    // The main checkout is untouched.
    assert_eq!(
        git(&w.tgt_repo, &["symbolic-ref", "--short", "HEAD"]),
        "main"
    );
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "HEAD"]), main_head);
    assert_eq!(
        std::fs::read_to_string(w.tgt_repo.join("README.md")).unwrap(),
        readme
    );
}

#[tokio::test]
async fn a_main_checkout_at_the_sessions_commit_takes_it() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    let at = mini_main_at_the_sessions_commit(&w, false);
    let rec = w.prepared().await;
    assert!(rec.adopted, "{:?}", rec.detail);
    assert_eq!(rec.main_aside, None);
    assert_eq!(rec.workdir.as_deref(), Some(w.tgt_repo.as_path()));
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "HEAD"]), at);
    assert_eq!(
        std::fs::read_to_string(w.tgt_repo.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert!(!w.tgt_repo.join(".claude/worktrees").exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_main_checkout_ahead_of_the_session_gets_a_worktree_named_after_the_branch() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    track_origin(&w);
    let ahead = mini_main_at_the_sessions_commit(&w, true);
    let rec = w.prepared().await;
    assert_aside(
        &w,
        &rec,
        git::MainAside::Ahead,
        "main",
        "main-moved-1",
        &ahead,
        "hello\n",
    );
    assert_eq!(
        git(&w.tgt_repo, &["status", "--porcelain"]),
        "",
        "nothing merged into the main checkout"
    );
    // The session is told where it is and why.
    let id = w.move_id();
    target::go(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    let calls = w.tgt.calls();
    let resume = &calls[index_of(&calls, "--bg --resume")];
    assert!(
        resume.contains("main checkout of the repo, on your branch, is on a newer commit than yours, so it was left as it is"),
        "{resume}"
    );
    assert!(
        resume.contains("branch `main-moved-1` at your commit, tracking `origin/main`"),
        "{resume}"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_main_checkout_that_went_another_way_gets_a_worktree() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    track_origin(&w);
    // The mini's main has a commit of its own the session lacks (and lacks the session's).
    write(&w.tgt_repo.join("README.md"), "hello from the mini\n");
    git(&w.tgt_repo, &["commit", "-qam", "the mini's own readme"]);
    let apart = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    let rec = w.prepared().await;
    assert_aside(
        &w,
        &rec,
        git::MainAside::Apart,
        "main",
        "main-moved-1",
        &apart,
        "hello from the mini\n",
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_dirty_main_checkout_on_the_target_is_left_alone() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    track_origin(&w);
    let head = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    write(&w.tgt_repo.join("README.md"), "someone's edit\n");
    let rec = w.prepared().await;
    assert_aside(
        &w,
        &rec,
        git::MainAside::Busy,
        "main",
        "main-moved-1",
        &head,
        "someone's edit\n",
    );
    // An abort removes the worktree and its branch; the main checkout keeps its edit.
    let id = w.move_id();
    abort(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Aborted);
    assert!(!w.tgt_repo.join(".claude/worktrees/main").exists());
    assert_eq!(git(&w.tgt_repo, &["branch", "--list", "main-moved-*"]), "");
    assert_eq!(
        std::fs::read_to_string(w.tgt_repo.join("README.md")).unwrap(),
        "someone's edit\n"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_taken_main_folder_gives_folder_and_branch_the_same_moved_name() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    track_origin(&w);
    let ahead = mini_main_at_the_sessions_commit(&w, true);
    // `.claude/worktrees/main` is taken, and so is the folder `main-moved-1` (its branch is not).
    let wts = w.tgt_repo.join(".claude/worktrees");
    std::fs::create_dir_all(wts.join("main")).unwrap();
    std::fs::create_dir_all(wts.join("main-moved-1")).unwrap();
    let rec = w.prepared().await;
    assert_aside(
        &w,
        &rec,
        git::MainAside::Ahead,
        "main-moved-2",
        "main-moved-2",
        &ahead,
        "hello\n",
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_second_move_beside_the_main_checkout_that_fails_leaves_the_first_alone() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    track_origin(&w);
    let ahead = mini_main_at_the_sessions_commit(&w, true);
    let first = w.prepared().await;
    assert_aside(
        &w,
        &first,
        git::MainAside::Ahead,
        "main",
        "main-moved-1",
        &ahead,
        "hello\n",
    );
    let wt = first.workdir.clone().unwrap();
    // The first one's session works there meanwhile.
    write(&wt.join("mine.txt"), "the first session's\n");
    let refs_before = git(&w.tgt_repo, &["for-each-ref"]);
    // A second move of the same kind into the same repo, whose bundle turns out bad once its
    // folder is picked.
    let (id, id2) = (w.move_id(), "m2ndmoveaa".to_owned());
    let ctx = &w.tgt.ctx;
    std::fs::copy(
        ctx.file(&id, "manifest.json"),
        ctx.file(&id2, "manifest.json"),
    )
    .unwrap();
    std::fs::create_dir_all(ctx.file(&id2, "d")).unwrap();
    std::fs::write(ctx.file(&id2, "d").join("code.bundle"), "not a bundle").unwrap();
    let mut cmd = w.unpack_cmd(PackRef::default());
    cmd.move_id = id2.clone();
    target::unpack(ctx, cmd).unwrap();
    let second = w.tgt.settle(&id2).await;
    assert_eq!(second.step, MoveStep::Failed);
    // It picked a folder of its own (not the first's), and its undo removed only that.
    let wts = w.tgt_repo.join(".claude/worktrees");
    let err = second.error.clone().unwrap_or_default();
    assert!(err.contains("bundle"), "it failed at its bundle: {err}");
    assert!(
        !wts.join("main-moved-2").exists(),
        "its own folder, removed"
    );
    assert_eq!(second.workdir, None, "the record no longer names it");
    assert_eq!(
        git(&w.tgt_repo, &["branch", "--list", "main-moved-2"]),
        "",
        "{:?}",
        second.error
    );
    // The first one's worktree, work and branch are all there.
    assert_eq!(
        git(&wt, &["symbolic-ref", "--short", "HEAD"]),
        "main-moved-1"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("mine.txt")).unwrap(),
        "the first session's\n"
    );
    assert!(git(&w.tgt_repo, &["worktree", "list"]).contains("main-moved-1"));
    assert_eq!(git(&w.tgt_repo, &["for-each-ref"]), refs_before);
    assert_eq!(w.tgt.rec(&id).step, MoveStep::Prepared);
    // Another move claims the freed folder and works there; then the server aborts the
    // failed move: its second undo must not touch that folder.
    let third = wts.join("main-moved-2").display().to_string();
    git(
        &w.tgt_repo,
        &["worktree", "add", "-q", "-b", "third-move", &third],
    );
    write(&wts.join("main-moved-2/third.txt"), "the third session's\n");
    abort(&w.tgt.ctx, &id2).unwrap();
    assert_eq!(w.tgt.settle(&id2).await.step, MoveStep::Aborted);
    assert_eq!(
        std::fs::read_to_string(wts.join("main-moved-2/third.txt")).unwrap(),
        "the third session's\n"
    );
    assert_eq!(
        git(&w.tgt_repo, &["branch", "--list", "third-move"]),
        "+ third-move"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn the_note_names_an_upstream_only_when_the_new_branch_has_one() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    // The session's `main` tracks a remote the mini doesn't have.
    let origin = w.root.join("origin.git").display().to_string();
    git(&w.repo, &["remote", "add", "up", &origin]);
    git(&w.repo, &["fetch", "-q", "up"]);
    git(
        &w.repo,
        &["branch", "-q", "--set-upstream-to=up/main", "main"],
    );
    mini_main_at_the_sessions_commit(&w, true);
    let rec = w.prepared().await;
    assert_eq!(rec.main_aside, Some(git::MainAside::Ahead));
    let wt = rec.workdir.unwrap();
    assert_eq!(wt, w.tgt_repo.join(".claude/worktrees/main"));
    let id = w.move_id();
    target::go(&w.tgt.ctx, &id).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    let calls = w.tgt.calls();
    let resume = &calls[index_of(&calls, "--bg --resume")];
    assert!(
        resume.contains("You are on branch `main-moved-1` at your commit; all changes"),
        "{resume}"
    );
    assert!(!resume.contains("tracking"), "{resume}");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn beside_a_main_checkout_with_the_same_upstream_folder_and_branch_agree() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    track_origin(&w);
    // The mini's main checkout is on `trunk`, tracking the session's upstream, and ahead; its
    // `main` is behind the session's commit and checked out nowhere (reusable).
    git(
        &w.tgt_repo,
        &["checkout", "-q", "-b", "trunk", "--track", "origin/main"],
    );
    let ahead = mini_main_at_the_sessions_commit(&w, true);
    let main_before = git(&w.tgt_repo, &["rev-parse", "main"]);
    // Its folder `main` is taken: folder and branch both `main-moved-1`, never `main` reused.
    std::fs::create_dir_all(w.tgt_repo.join(".claude/worktrees/main")).unwrap();
    let rec = w.prepared().await;
    assert_eq!(rec.main_aside, Some(git::MainAside::Ahead));
    let wt = rec.workdir.clone().unwrap();
    assert_eq!(wt, w.tgt_repo.join(".claude/worktrees/main-moved-1"));
    assert_eq!(rec.ref_name.as_deref(), Some("main-moved-1"));
    assert_eq!(
        git(&wt, &["symbolic-ref", "--short", "HEAD"]),
        "main-moved-1"
    );
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "main"]), main_before);
    assert_eq!(git(&w.tgt_repo, &["rev-parse", "HEAD"]), ahead);
    assert_eq!(
        git(&w.tgt_repo, &["symbolic-ref", "--short", "HEAD"]),
        "trunk"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_changed_home_gets_a_new_worktree() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    let head = git(&w.tgt_repo, &["rev-parse", "HEAD"]);
    home::put(
        &w.tgt.ctx.state_dir,
        &w.sid,
        home::HomeRecord {
            profile: None,
            home: git::Home {
                top: w.tgt_repo.clone(),
                branch: Some("main".into()),
                upstream: Some("origin/main".into()),
                head: head.clone(),
                kept: head,
                index_tree: None,
                leave: Vec::new(),
            },
            left_at: std::time::SystemTime::now(),
        },
    )
    .unwrap();
    // The owner's own change since the session left.
    write(&w.tgt_repo.join("README.md"), "the owner's\n");
    let rec = w.prepared().await;
    assert!(rec.home.is_none());
    let wt = rec.workdir.unwrap();
    assert!(
        wt.starts_with(w.tgt_repo.join(".claude/worktrees")),
        "{}",
        wt.display()
    );
    assert_eq!(
        std::fs::read_to_string(w.tgt_repo.join("README.md")).unwrap(),
        "the owner's\n"
    );
    lock::clear_moving(&w.sid);
}

/// A session that named a hidden home folder, a home env file and `/tmp` paths in its
/// transcript: the move carries none of them, never asks Deploy about them, and leaves the
/// source's copies as they are. Nor does its project memory or the profile's rules go.
#[tokio::test]
async fn a_move_carries_nothing_from_outside_the_checkout() {
    let mut w = World::new(false, false, Duration::from_secs(20)).await;
    let home = w.root.join("home");
    let st = home.join(".app-state");
    let tmp = w.root.join("tmp/job/notes.txt");
    let main = w.repo.canonicalize().unwrap();
    let outside = [
        (st.join("results/r1.json"), "{\"ok\":true}"),
        (st.join("signing"), "FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000"),
        (home.join(".app.env"), "export A_TOKEN=VALUE-A-FAKE\n"),
        (tmp.clone(), "scratch\n"),
        (
            crate::fleet::agent::sync::memory_dir(&w.src.cfg, &main).join("MEMORY.md"),
            "- the deploy needs the signing key\n",
        ),
        (w.src.cfg.join("rules/house.md"), "a rule\n"),
    ];
    for (p, body) in &outside {
        write(p, body);
    }
    w.append(&[json!({"type": "assistant", "uuid": "a9", "cwd": w.folder, "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": format!("source ~/.app.env && cd ~/.app-state && ./run.sh \"$A_TOKEN\" > /tmp/out.txt; cat {}", tmp.display())}},
        {"type": "tool_use", "id": "t10", "name": "Read", "input": {"file_path": st.join("results/r1.json")}}
    ]}})]);
    let listing = |dir: &Path| {
        let mut all = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                if e.file_type().unwrap().is_dir() {
                    stack.push(e.path());
                }
                all.push(e.path());
            }
        }
        all.sort();
        all
    };
    let before = listing(&home);
    // Reading Deploy at all, on either side, fails the test.
    let never: DeployRead = Arc::new(|| panic!("Deploy was read"));
    let home2 = w.root.join("home2");
    std::fs::create_dir_all(&home2).unwrap();
    w.tgt = machine_in(
        &w.root,
        "mini-1",
        &w.link,
        &w.transcript(),
        &w.tgt_repo,
        BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
        Duration::from_secs(20),
        &home2,
        Some(never.clone()),
    );
    std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
    let mut c = clone_ctx(&w.src.ctx);
    (c.deploy, c.deploy_compare) = (never.clone(), never);
    w.src.ctx = Arc::new(c);
    w.start(true);
    let id = w.move_id();
    let up = w.src.settle(&id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    let said = up.detail.clone().unwrap_or_default();
    assert!(
        !said.contains("carrying") && !said.contains("app-state"),
        "{said}"
    );
    // The pack, as sent (every entry's name, and the manifest).
    let pack = up.pack.clone().unwrap();
    let bytes = w.store.lock().unwrap().uploads[&pack.upload_id].bytes();
    let mut ar = tar::Archive::new(zstd::Decoder::new(&bytes[..]).unwrap());
    for e in ar.entries().unwrap() {
        let p = e.unwrap().path().unwrap().into_owned();
        assert!(super::pack::allowed(&p), "{}", p.display());
        let name = p.to_string_lossy();
        assert!(
            !["app-state", "app.env", "MEMORY.md", "house.md", "notes.txt"]
                .iter()
                .any(|n| name.contains(n)),
            "{name}"
        );
    }
    let (_, into) = uploaded_pack(&w, &up, "pack-check");
    let manifest = std::fs::read_to_string(into.join("manifest.json")).unwrap();
    for n in ["app-state", "infra", "A_TOKEN", "signing", "\"deps\""] {
        assert!(!manifest.contains(n), "{n}: {manifest}");
    }

    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    target::go(&w.tgt.ctx, &id).unwrap();
    let done = w.tgt.settle(&id).await;
    assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
    let written: Vec<PathBuf> = listing(&home2);
    assert!(written.is_empty(), "{written:?}");
    assert!(!w.tgt.cfg.join("rules").exists());
    let tmain = w.tgt_repo.canonicalize().unwrap();
    assert!(!crate::fleet::agent::sync::memory_dir(&w.tgt.cfg, &tmain).exists());
    // The session is told, in one line, and nothing of what it used is named.
    let calls = w.tgt.calls();
    let line = &calls[index_of(&calls, &format!("--bg --resume {}", w.sid))];
    assert!(
        line.contains(
            "Files outside the work tree did not come: reinstall or rebuild what you need. \
             The job's tmp folder on laptop is deleted; other files outside the work tree stay \
             on laptop."
        ),
        "{line}"
    );
    assert!(
        !line.contains("app-state") && !line.contains("infra"),
        "{line}"
    );

    // The source, once it has cleaned up: every file where it was, as it was, no marker.
    source::finish(&w.src.ctx, &id).unwrap();
    let done = w.src.settle(&id).await;
    assert_eq!(done.step, MoveStep::Done, "{:?}", done.error);
    assert_eq!(listing(&home), before);
    for (p, body) in &outside {
        assert_eq!(&std::fs::read_to_string(p).unwrap(), body);
    }
    lock::clear_moving(&w.sid);
}

/// The pack an older source would have made of the one `up` uploaded: with home folders,
/// (when `homes`), project memory, rules and what its manifest said of them. Uploaded as this
/// one's.
async fn as_an_older_source(w: &World, up: &AgentMove, rsync: bool, homes: bool) -> PackRef {
    let (_, dir) = uploaded_pack(w, up, "older");
    let mut m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    m["deps"] = json!({
        "folders": [{"path": ".app-state", "files": 1, "bytes": 2}],
        "home_files": [".app-state/r1.json"],
        "secret_files": [".app-state/signing"],
        "env_files": [{"path": ".app.env", "keys": ["A_TOKEN"]}],
        "memory": ["0/MEMORY.md"],
        "rules": ["house.md"],
        "tools": ["build/app"],
        "toolchains": ["JDK"],
        "not_carried": [{"path": "~/Documents", "bytes": 0, "why": "not a hidden folder"}],
        "deploy_not_compared": true,
    });
    let mut parts = vec![
        ("memory/0/MEMORY.md", "- a note\n"),
        ("rules/house.md", "a rule\n"),
    ];
    if homes {
        parts.push(("home/.app-state/r1.json", "{}"));
    } else {
        for k in ["folders", "home_files", "secret_files"] {
            m["deps"].as_object_mut().unwrap().remove(k);
        }
    }
    if rsync {
        // They came with the other files, into the target's inbox.
        let n = m["sent"]["files"].as_u64().unwrap();
        m["sent"]["files"] = (n + parts.len() as u64).into();
        for (name, body) in &parts {
            write(&w.tgt.ctx.file(&up.id, "in").join(name), body);
        }
    } else {
        for (name, body) in &parts {
            write(&dir.join(name), body);
        }
    }
    std::fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
    let out = w.root.join("older.tar.zst");
    let enc = zstd::Encoder::new(std::fs::File::create(&out).unwrap(), 3).unwrap();
    let mut tar = tar::Builder::new(enc);
    let mut stack = vec![dir.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                tar.append_path_with_name(e.path(), e.path().strip_prefix(&dir).unwrap())
                    .unwrap();
            }
        }
    }
    tar.into_inner().unwrap().finish().unwrap();
    upload(w, &out).await
}

/// An older source's memory, rules and other dependencies, with no home folders: passed over,
/// whichever way they came, and the move goes on.
#[tokio::test]
async fn an_older_sources_files_from_outside_the_checkout_are_ignored() {
    for rsync in [false, true] {
        if rsync && !have_rsync() {
            eprintln!("rsync is not installed: skipped");
            continue;
        }
        let mut w = World::new(true, false, Duration::from_secs(20)).await;
        let home2 = w.root.join("home2");
        std::fs::create_dir_all(&home2).unwrap();
        w.tgt = machine_in(
            &w.root,
            "mini-1",
            &w.link,
            &w.transcript(),
            &w.tgt_repo,
            BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
            Duration::from_secs(20),
            &home2,
            Some(Arc::new(|| panic!("Deploy was read"))),
        );
        std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
        let src = shipping(&w.src, rsync.then(|| local_ship(&w, &w.tgt, FAKE_SSH)));
        start_rsync(&w, &src);
        let id = w.move_id();
        let up = settle_ctx(&src, &id).await;
        assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
        assert_eq!(up.rsync_done, rsync, "{:?}", up.rsync_skipped);
        let pack = as_an_older_source(&w, &up, rsync, false).await;
        target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
        let rec = w.tgt.settle(&id).await;
        assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
        let wt = rec.workdir.clone().unwrap();
        assert!(wt.join("notes/plan.md").is_file());
        for part in ["home", "memory", "rules"] {
            assert!(!wt.join(part).exists(), "{part}");
        }
        target::go(&w.tgt.ctx, &id).unwrap();
        let done = w.tgt.settle(&id).await;
        assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
        assert_eq!(std::fs::read_dir(&home2).unwrap().count(), 0);
        assert!(!w.tgt.cfg.join("rules").exists());
        let tmain = w.tgt_repo.canonicalize().unwrap();
        assert!(!crate::fleet::agent::sync::memory_dir(&w.tgt.cfg, &tmain).exists());
        assert!(!w.tgt.ctx.file(&id, "d").exists() && !w.tgt.ctx.file(&id, "in").exists());
        let calls = w.tgt.calls();
        let line = &calls[index_of(&calls, &format!("--bg --resume {}", w.sid))];
        assert!(
            !line.contains("app-state") && !line.contains("JDK"),
            "{line}"
        );
        lock::clear_moving(&w.sid);
    }
}

/// An older source that carried home folders (this machine was updated between its question and
/// its pack) would rename them after the move, and delete them later: refused before the commit,
/// so the session runs on there with its folder as it was.
#[tokio::test]
async fn an_older_sources_home_folders_are_refused_before_the_commit() {
    for rsync in [false, true] {
        if rsync && !have_rsync() {
            eprintln!("rsync is not installed: skipped");
            continue;
        }
        let w = World::new(true, false, Duration::from_secs(20)).await;
        let state = w.root.join("home/.app-state");
        write(&state.join("r1.json"), "{}");
        let src = shipping(&w.src, rsync.then(|| local_ship(&w, &w.tgt, FAKE_SSH)));
        start_rsync(&w, &src);
        let id = w.move_id();
        let up = settle_ctx(&src, &id).await;
        assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
        assert_eq!(up.rsync_done, rsync, "{:?}", up.rsync_skipped);
        let pack = as_an_older_source(&w, &up, rsync, true).await;
        target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
        let rec = w.tgt.settle(&id).await;
        assert_eq!(rec.step, MoveStep::Failed);
        let why = rec.error.unwrap();
        assert!(
            why.contains("mini-1 was updated while this move was starting; move the session again"),
            "{why}"
        );
        // Nothing of it stays on the target, and no session started there.
        assert!(!w.tgt.ctx.file(&id, "d").exists() && !w.tgt.ctx.file(&id, "in").exists());
        assert!(!w.tgt_repo.join(".claude/worktrees/feat").exists());
        assert!(!w.tgt.calls().iter().any(|c| c.contains("--bg")));

        // The server aborts a move its target failed: the source goes on, as it was.
        source::abort(&src, &id, Some(&why)).unwrap();
        let back = settle_ctx(&src, &id).await;
        assert_eq!(back.step, MoveStep::Aborted, "{:?}", back.error);
        assert!(back.respawned, "{:?}", back.detail);
        let calls = w.src.calls_with_respawn().await;
        assert!(
            index_of(&calls, "stop") < index_of(&calls, "respawn"),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.contains("|rm ")), "{calls:?}");
        assert!(w.folder.join("notes/plan.md").is_file());
        assert_eq!(
            std::fs::read_to_string(state.join("r1.json")).unwrap(),
            "{}"
        );
        for (dir, only) in [(&state, "r1.json"), (&w.root.join("home"), ".app-state")] {
            let names: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(names, [only]);
        }
        lock::clear_moving(&w.sid);
    }
}

/// Files in an idle session's job tmp folder are deleted with the job: it is wound down for them
/// first, as a busy one is; with the folder empty, or by force, it is not.
#[tokio::test]
async fn an_idle_session_with_files_in_its_jobs_tmp_folder_is_wound_down() {
    for (file, force) in [(true, false), (false, false), (true, true)] {
        let w = World::new(true, false, Duration::from_secs(20)).await;
        // Without its schedules, which wind it down too.
        w.without_schedules();
        let tmp = w.src.cfg.join("jobs").join(&w.job).join("tmp");
        std::fs::create_dir_all(tmp.join("empty")).unwrap();
        if file {
            write(&tmp.join("run/out.txt"), "x");
        }
        w.will_answer("Handover: nothing");
        w.start(force);
        let rec = w.src.settle(&w.move_id()).await;
        assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
        let told = file && !force;
        assert_eq!(rec.wind_down_sent, told, "file {file}, force {force}");
        assert_eq!(rec.handover.is_some(), told);
        lock::clear_moving(&w.sid);
    }
}

/// The check says that the job's tmp folder is deleted when it holds anything: how many files
/// and their size, no names, never blocking.
#[tokio::test]
async fn the_check_says_when_the_jobs_tmp_folder_holds_files() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let tmp = w.src.cfg.join("jobs").join(&w.job).join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    for files in [0, 1, 2] {
        if files > 0 {
            write(&tmp.join(format!("private-{files}.txt")), &"x".repeat(1024));
        }
        let survey = check::survey_once(
            &w.src.ctx,
            "default",
            &format!("m0123456789abcde{files}"),
            check::SurveyCmd {
                move_id: format!("m0123456789abcde{files}"),
                session_id: w.sid.clone(),
                to: "mini-1".into(),
                tree: true,
                git: Some(crate::fleet::proto::GitRoutes {
                    fetch: false,
                    push: false,
                }),
                ..Default::default()
            },
        )
        .await;
        let notes: Vec<_> = survey
            .findings
            .iter()
            .filter(|f| f.text.contains("tmp folder"))
            .collect();
        let said = match files {
            0 => {
                assert!(notes.is_empty(), "{notes:?}");
                continue;
            }
            1 => "the job's tmp folder on laptop holds 1 file (1 KiB): its files are deleted there",
            _ => {
                "the job's tmp folder on laptop holds 2 files (2 KiB): its files are deleted there"
            }
        };
        assert_eq!(notes.len(), 1);
        assert!(
            !notes[0].blocking && notes[0].text.starts_with(said),
            "{notes:?}"
        );
        assert!(notes[0].text.contains("`.scratch/`") && !notes[0].text.contains("private"));
    }
    lock::clear_moving(&w.sid);
}

/// Project memory is config sync's: a machine where it is off (or doesn't cover the session's
/// profile) says in the check that it does not come along, never blocking.
#[tokio::test]
async fn the_check_says_when_project_memory_does_not_come_along() {
    use crate::fleet::proto::{GitRoutes, MoveSurvey};
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let git = Some(GitRoutes {
        fetch: false,
        push: false,
    });
    for synced in [true, false] {
        let with = |m: &Machine| MoveCtx {
            memory_syncs: Arc::new(move || synced),
            ..clone_ctx(&m.ctx)
        };
        let survey = check::survey_once(
            &with(&w.src),
            "default",
            "m0123456789abcdef",
            check::SurveyCmd {
                move_id: "m0123456789abcdef".into(),
                session_id: w.sid.clone(),
                to: "mini-1".into(),
                tree: true,
                git,
                ..Default::default()
            },
        )
        .await;
        let found = check::check_once(
            &with(&w.tgt),
            "m0123456789abcdef",
            check::CheckCmd {
                move_id: "m0123456789abcdef".into(),
                session_id: w.sid.clone(),
                from: "laptop".into(),
                repo: Some("app".into()),
                survey: Some(MoveSurvey::default()),
                tree: true,
                git,
                ..Default::default()
            },
        )
        .await;
        for (findings, machine) in [(&survey.findings, "laptop"), (&found, "mini-1")] {
            let notes: Vec<_> = findings
                .iter()
                .filter(|f| f.text.contains("project memory does not come along"))
                .collect();
            assert_eq!(notes.len(), usize::from(!synced), "{findings:?}");
            assert!(notes
                .iter()
                .all(|f| !f.blocking && f.text.ends_with(&format!("on {machine}"))));
        }
    }
    lock::clear_moving(&w.sid);
}

/// An `ssh` for tests that runs the command here, as the target's SSH server would there (its
/// options and the host name are skipped).
const FAKE_SSH: &str = r#"#!/bin/sh
echo "$*" >> "$SSH_LOG"
while [ $# -gt 0 ]; do
  case "$1" in
    -F|-o|-l|-p) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
shift
exec sh -c "$*"
"#;

/// `pooltime agent move-inbox ID` on the fake target: its inbox in `$TGT_STATE`.
const FAKE_POOLTIME: &str = r#"#!/bin/sh
[ "$1 $2" = "agent move-inbox" ] || exit 2
d="$TGT_STATE/moves/$3.in"
mkdir -p "$d" && chmod 700 "$d" && echo "$d"
"#;

/// Whether rsync is installed here (the tests that run it say so and pass without it).
fn have_rsync() -> bool {
    std::process::Command::new("rsync")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A [`ship::Ship`] reaching `tgt` through `ssh_script` (an `ssh` stand-in) with the real rsync.
fn local_ship(w: &World, tgt: &Machine, ssh_script: &str) -> ship::Ship {
    let bin = w.root.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [("ssh", ssh_script), ("pooltime", FAKE_POOLTIME)] {
        crate::test_scripts::script(&bin.join(name), body);
    }
    ship::Ship {
        hosts: ship::Hosts::Fixed(
            vec![crate::fleet::proto::SshHost {
                name: "mini-1".into(),
                host_key: crate::fleet::ssh::hostkey::public_from_bytes([7; 32]),
                online: true,
                location: None,
            }],
            "laptop".into(),
        ),
        exe: bin.join("pooltime"),
        pooltime_home: w.root.join("pooltime-home"),
        ssh: bin.join("ssh"),
        rsync: "rsync".into(),
        env: vec![
            (
                "POOLTIME_BIN".into(),
                bin.join("pooltime").display().to_string(),
            ),
            ("TGT_STATE".into(), tgt.ctx.state_dir.display().to_string()),
            ("SSH_LOG".into(), bin.join("ssh.log").display().to_string()),
        ],
        pause: Duration::from_millis(10),
    }
}

/// The source's context with `ship` set.
fn shipping(m: &Machine, ship: Option<ship::Ship>) -> Arc<MoveCtx> {
    Arc::new(MoveCtx {
        ship: ship.map(Arc::new),
        ..clone_ctx(&m.ctx)
    })
}

/// Start the move from `src` asking for rsync.
fn start_rsync(w: &World, src: &Arc<MoveCtx>) {
    source::start(
        src,
        "default",
        StartCmd {
            move_id: w.move_id(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: true,
            rsync: true,
            tree: true,
            git: w.git_plan(),
        },
    )
    .unwrap();
}

/// What the server holds of the pack `up` uploaded, read into a folder of its own.
fn uploaded_pack(w: &World, up: &AgentMove, name: &str) -> (pack::Manifest, PathBuf) {
    let pack = up.pack.clone().unwrap();
    let bytes = w.store.lock().unwrap().uploads[&pack.upload_id].bytes();
    let pf = w.root.join(format!("{name}.zst"));
    std::fs::write(&pf, bytes).unwrap();
    let into = w.root.join(name);
    (pack::read(&pf, &into).unwrap(), into)
}

#[tokio::test]
async fn files_go_with_rsync_over_ssh_and_only_the_manifest_through_the_server() {
    if !have_rsync() {
        eprintln!("rsync is not installed: skipped");
        return;
    }
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let src = shipping(&w.src, Some(local_ship(&w, &w.tgt, FAKE_SSH)));
    start_rsync(&w, &src);
    let id = w.move_id();
    let up = settle_ctx(&src, &id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    assert!(up.rsync_done, "{:?}", up.rsync_skipped);
    let said = up.detail.clone().unwrap_or_default();
    assert!(said.contains("files copied with rsync over ssh"), "{said}");
    // Through the server, only the manifest.
    let (m, into) = uploaded_pack(&w, &up, "rsync-pack");
    let sent = m
        .extra
        .sent
        .clone()
        .expect("the manifest says the files were sent");
    assert!(sent.files >= 3, "{sent:?}");
    assert!(!into.join("code.bundle").exists() && !into.join("ignored").exists());
    // The files wait in the target's inbox, in the pack's layout; nothing is left here.
    let inbox = w.tgt.ctx.file(&id, "in");
    assert!(inbox.join("code.bundle").is_file());
    assert_eq!(
        std::fs::read_to_string(inbox.join("ignored/notes/plan.md")).unwrap(),
        "the plan\n"
    );
    assert!(inbox
        .join(format!("conversation/projects/{}.jsonl", w.sid))
        .is_file());
    assert!(!src.file(&id, "out").exists() && !src.file(&id, "ssh").exists());
    let log = std::fs::read_to_string(w.root.join("fake-bin/ssh.log")).unwrap();
    assert!(log.contains("BatchMode=yes"), "{log}");
    assert!(log.contains("mini-1.pooltime"), "{log}");
    // The target takes them as if they came in the pack.
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    let wt = rec.workdir.unwrap();
    assert_eq!(
        std::fs::read_to_string(wt.join("notes/plan.md")).unwrap(),
        "the plan\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("notes/written.md")).unwrap(),
        "the session wrote this\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert!(!inbox.exists(), "the inbox became the unpack folder");
    assert!(!w.tgt.ctx.file(&id, "d").exists());
    lock::clear_moving(&w.sid);
}

/// A fleet server or agent restarting under a move cuts its rsync (ssh exits 255): the move
/// tries again and its files all arrive, still over ssh. The cut is made with `dd`, as GNU
/// `head` keeps the first bytes to itself, so the two rsyncs would wait for each other.
#[tokio::test]
async fn a_move_whose_ssh_connection_is_cut_copies_again() {
    if !have_rsync() {
        eprintln!("rsync is not installed: skipped");
        return;
    }
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let cut_once = FAKE_SSH.replace(
        "exec sh -c",
        "case \"$*\" in *--server*)\n  if [ ! -e \"$SSH_LOG.cut\" ]; then\n    \
         : > \"$SSH_LOG.cut\"\n    dd bs=1 count=700 2>/dev/null | sh -c \"$*\"\n    exit 255\n  fi ;;\nesac\n\
         exec sh -c",
    );
    let src = shipping(&w.src, Some(local_ship(&w, &w.tgt, &cut_once)));
    start_rsync(&w, &src);
    let id = w.move_id();
    let up = settle_ctx(&src, &id).await;
    assert!(w.root.join("fake-bin/ssh.log.cut").exists(), "it was cut");
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    assert!(up.rsync_done, "{:?}", up.rsync_skipped);
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert_eq!(
        std::fs::read_to_string(rec.workdir.unwrap().join("notes/plan.md")).unwrap(),
        "the plan\n"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_failed_rsync_sends_the_whole_pack_instead() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let refused = "#!/bin/sh\necho \"pooltime ssh: mini-1: mini-1 takes shells only from the \
                   machines in its [shell] allow_from\" >&2\nexit 255\n";
    let src = shipping(&w.src, Some(local_ship(&w, &w.tgt, refused)));
    start_rsync(&w, &src);
    let id = w.move_id();
    let up = settle_ctx(&src, &id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    assert!(!up.rsync_done);
    let why = up.rsync_skipped.clone().unwrap_or_default();
    assert!(why.contains("allow_from"), "{why}");
    let said = up.detail.clone().unwrap_or_default();
    assert!(said.contains("sent as a pack:"), "{said}");
    // The whole pack, as before.
    let (m, into) = uploaded_pack(&w, &up, "fallback-pack");
    assert!(m.extra.sent.is_none());
    assert!(into.join("ignored/notes/plan.md").is_file());
    assert!(!src.file(&id, "out").exists());
    // What a cut rsync left in the target's inbox goes once the pack is in place.
    let inbox = w.tgt.ctx.file(&id, "in");
    write(&inbox.join("ignored/notes/partial.json"), "{");
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert!(rec.workdir.unwrap().join("notes/plan.md").is_file());
    assert!(!inbox.exists(), "a partial inbox is not kept");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_source_that_cannot_rsync_sends_the_pack_and_says_why() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let src = shipping(&w.src, None);
    start_rsync(&w, &src);
    let id = w.move_id();
    let up = settle_ctx(&src, &id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    let said = up.detail.clone().unwrap_or_default();
    assert!(
        said.contains("sent as a pack: rsync or ssh is missing here"),
        "{said}"
    );
    let (m, into) = uploaded_pack(&w, &up, "no-ship-pack");
    assert!(m.extra.sent.is_none() && into.join("code.bundle").is_file());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn files_sent_for_a_move_the_target_gives_up_go_and_no_more_come() {
    if !have_rsync() {
        eprintln!("rsync is not installed: skipped");
        return;
    }
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let src = shipping(&w.src, Some(local_ship(&w, &w.tgt, FAKE_SSH)));
    start_rsync(&w, &src);
    let id = w.move_id();
    assert_eq!(settle_ctx(&src, &id).await.step, MoveStep::Uploaded);
    let inbox = w.tgt.ctx.file(&id, "in");
    assert!(inbox.is_dir());
    // Aborted before the target heard of it: the inbox goes, and a late one is refused.
    super::abort(&w.tgt.ctx, &id).unwrap();
    assert!(!inbox.exists());
    assert!(inbox::open(&w.tgt.ctx.state_dir, &id).is_err());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_whole_tree_move_takes_the_files_less_build_output_and_removes_the_old_worktree() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // Not git-ignored: goes whatever its name. Ignored build output (target/, a node_modules
    // in the ignored notes) stays.
    write(&w.folder.join("build/keep.txt"), "not ignored\n");
    write(&w.folder.join("notes/node_modules/x.js"), "built\n");
    // Build output that is no note: it goes with the old worktree.
    write(&w.folder.join("target/debug/app"), "built\n");
    let rec = w.prepared().await;
    let id = w.move_id();
    let wt = rec.workdir.clone().unwrap();
    let read = |rel: &str| std::fs::read_to_string(wt.join(rel)).ok();
    assert_eq!(read("notes/plan.md").as_deref(), Some("the plan\n"));
    assert_eq!(
        read("notes/written.md").as_deref(),
        Some("the session wrote this\n")
    );
    assert_eq!(read("build/keep.txt").as_deref(), Some("not ignored\n"));
    assert_eq!(read("README.md").as_deref(), Some("hello, moved\n"));
    assert!(!wt.join("target").exists());
    assert!(!wt.join("notes/node_modules").exists());
    let m = target_manifest(&w.tgt, &id);
    let t = m.extra.tree.unwrap();
    assert!(t
        .files
        .iter()
        .any(|f| f.path == Path::new("notes/plan.md") && f.size == 9));
    // git carries what it sees: only ignored files go as files.
    assert!(!t
        .files
        .iter()
        .any(|f| f.path == Path::new("build/keep.txt")));

    // The old worktree goes with `git worktree remove`, the job with `claude rm`.
    std::fs::write(
        w.src.fake.join("rm-worktree"),
        w.folder.to_string_lossy().as_bytes(),
    )
    .unwrap();
    source::finish(&w.src.ctx, &id).unwrap();
    let done = w.src.settle(&id).await;
    assert_eq!(done.step, MoveStep::Done, "{:?}", done.error);
    assert_eq!(done.detail, None);
    assert!(!w.folder.exists());
    assert!(!git(&w.repo, &["worktree", "list"]).contains(".claude/worktrees/feat"));
    assert!(!w.src.ctx.file(&id, "left").exists());
    assert!(w.src.calls().iter().any(|c| *c == format!("rm {}", w.job)));
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_whole_tree_move_asks_the_session_to_clean_first() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    w.will_answer("Handover: nothing running");
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    let job_state =
        std::fs::read_to_string(w.src.cfg.join("jobs").join(&w.job).join("state.json")).unwrap();
    assert!(job_state.contains("clean this project's build output"));
    assert!(job_state.contains("Never run `git clean -x`"));
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_move_from_an_older_server_or_peer_is_refused_naming_it() {
    use crate::fleet::proto::{CheckKind, GitRoutes, MoveSurvey};
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let newer = |m: &str| format!("{m} needs a newer pooltime (update the fleet)");
    // A start without the whole tree or the commits' plan (an older server): refused before
    // anything is done, and the session is untouched.
    for (tree, git) in [(false, w.git_plan()), (true, None)] {
        let err = source::start(
            &w.src.ctx,
            "default",
            StartCmd {
                move_id: w.move_id(),
                session_id: w.sid.clone(),
                to: "mini-1".into(),
                force: false,
                rsync: false,
                tree,
                git,
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), newer("the fleet server"));
        assert!(w.src.ctx.moves.get(&w.move_id()).is_none());
        assert!(w.src.calls().is_empty(), "{:?}", w.src.calls());
    }
    // Its check says so: the source's survey…
    let routes = GitRoutes {
        fetch: false,
        push: false,
    };
    let survey = |tree, git| {
        check::survey_once(
            &w.src.ctx,
            "default",
            "m0123456789abcdef",
            check::SurveyCmd {
                move_id: "m0123456789abcdef".into(),
                session_id: w.sid.clone(),
                to: "mini-1".into(),
                tree,
                git,
                ..Default::default()
            },
        )
    };
    let s = survey(false, Some(routes)).await;
    assert_eq!(s.findings.len(), 1, "{:?}", s.findings);
    assert!(s.findings[0].blocking && s.findings[0].kind == CheckKind::Agent);
    assert_eq!(s.findings[0].text, newer("the fleet server"));
    // …and the target's check, of a source too old to survey, or an older server.
    let check = |survey, tree, git| {
        check::check_once(
            &w.tgt.ctx,
            "m0123456789abcdef",
            check::CheckCmd {
                move_id: "m0123456789abcdef".into(),
                session_id: w.sid.clone(),
                from: "laptop".into(),
                repo: Some("app".into()),
                survey,
                tree,
                git,
                ..Default::default()
            },
        )
    };
    let f = check(None, true, Some(routes)).await;
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].blocking);
    assert_eq!(f[0].text, newer("laptop"));
    let f = check(Some(MoveSurvey::default()), true, None).await;
    assert_eq!(f[0].text, newer("the fleet server"));
    // A pack from an older source (no whole tree, no git plan) is refused by the target.
    let up = w.uploaded().await;
    let pack = up.pack.unwrap();
    let mut m = {
        let bytes = w.store.lock().unwrap().uploads[&pack.upload_id].bytes();
        let pf = w.root.join("pack-old.zst");
        std::fs::write(&pf, bytes).unwrap();
        super::pack::read(&pf, &w.root.join("pack-old")).unwrap()
    };
    m.extra.tree = None;
    m.extra.git = None;
    let out = w.root.join("pack-older.zst");
    super::pack::write_files(&m, None, &w.root, &[], &[], &out).unwrap();
    let old = upload(&w, &out).await;
    target::unpack(&w.tgt.ctx, w.unpack_cmd(old)).unwrap();
    let rec = w.tgt.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(
        rec.error
            .as_deref()
            .is_some_and(|e| e.contains(&newer("laptop"))),
        "{:?}",
        rec.error
    );
    assert!(!w.tgt_repo.join(".claude/worktrees").exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_plus_line_in_the_move_file_is_ignored_and_never_fails_the_move() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // `+` lines of older versions, one naming build output: no error, nothing more carried.
    write(
        &w.folder.join(".pooltime/move"),
        "+target/\n+target/big.bin\n-notes/private/\n",
    );
    let s = check::survey_checkout(
        &check::SurveyPlaces {
            cfg: &w.src.cfg,
            job: None,
            deploy: None,
        },
        &check::SurveyCmd {
            session_id: w.sid.clone(),
            tree: true,
            ..Default::default()
        },
        &w.folder,
    );
    assert!(!s.findings.iter().any(|f| f.blocking), "{:?}", s.findings);
    assert!(
        s.findings
            .iter()
            .any(|f| f.text.contains("`+` lines") && f.text.contains("are ignored")),
        "{:?}",
        s.findings
    );
    let rec = w.prepared().await;
    let wt = rec.workdir.clone().unwrap();
    assert!(!wt.join("target").exists(), "build output stays");
    assert!(wt.join("notes/plan.md").is_file());
    lock::clear_moving(&w.sid);
}

/// A whole-tree world whose checkout has a git-ignored `.env` and an untracked, not-ignored
/// secret, both machines reading a Deploy that has `deploy`.
async fn tree_world_with_env(deploy: &[(&str, &str)]) -> World {
    use crate::secrets::{Entries, Keys, Secret};
    let mut w = World::new(true, false, Duration::from_secs(20)).await;
    write(
        &w.folder.join(".gitignore"),
        ".claude/worktrees/\nnotes/\ntarget/\n.env\n",
    );
    write(
        &w.folder.join(".env"),
        "API_KEY=VALUE-A-FAKE\nOTHER_KEY=VALUE-B-FAKE\n",
    );
    write(
        &w.folder.join("config/release.properties"),
        "keyPassword=VALUE-K-FAKE-123456\n",
    );
    let keys: BTreeMap<String, Secret> = deploy
        .iter()
        .map(|(k, v)| ((*k).to_owned(), Secret::new(*v)))
        .collect();
    let read: DeployRead = Arc::new(move || {
        Ok(Entries {
            keys: Keys::from(keys.clone()),
            files: BTreeMap::new(),
        })
    });
    let transcript = w.transcript();
    w.src = machine_in(
        &w.root,
        "laptop",
        &w.link,
        &transcript,
        &w.repo,
        BTreeMap::new(),
        Duration::from_secs(20),
        &w.root.join("home"),
        Some(read.clone()),
    );
    w.tgt = machine_in(
        &w.root,
        "mini-1",
        &w.link,
        &transcript,
        &w.tgt_repo,
        BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
        Duration::from_secs(20),
        &w.root.join("home2"),
        Some(read),
    );
    std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
    w
}

#[tokio::test]
async fn a_checkout_env_file_never_travels_and_its_keys_come_from_deploy() {
    let w =
        tree_world_with_env(&[("API_KEY", "VALUE-A-FAKE"), ("OTHER_KEY", "VALUE-B-FAKE")]).await;
    let up = w.uploaded().await;
    let pack = up.pack.clone().unwrap();
    let bytes = w.store.lock().unwrap().uploads[&pack.upload_id].bytes();
    let pf = w.root.join("pack-check.zst");
    std::fs::write(&pf, bytes).unwrap();
    let into = w.root.join("pack-check");
    let m = pack::read(&pf, &into).unwrap();
    assert!(!into.join("ignored/.env").exists());
    let manifest = std::fs::read_to_string(into.join("manifest.json")).unwrap();
    assert!(!manifest.contains("VALUE-"), "no value in the manifest");
    let t = m.extra.tree.unwrap();
    assert_eq!(t.env_files.len(), 1);
    assert_eq!(t.env_files[0].path, PathBuf::from(".env"));
    assert!(up.skipped.iter().any(|s| s.path == ".env"));
    assert!(up
        .skipped
        .iter()
        .any(|s| s.path == "config/release.properties"));
    // The untracked secret is not in the WIP commit either.
    let wip = up.code.clone().unwrap().wip.unwrap();
    let listed = git(&w.repo, &["ls-tree", "-r", "--name-only", &wip]);
    assert!(listed.contains("new.txt"), "{listed}");
    assert!(!listed.contains("release.properties"), "{listed}");

    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
    let rec = w.tgt.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    let wt = rec.workdir.unwrap();
    let env = std::fs::read_to_string(wt.join(".env")).unwrap();
    assert!(
        env.contains("VALUE-A-FAKE") && env.contains("VALUE-B-FAKE"),
        "{}",
        env.len()
    );
    assert!(!wt.join("config/release.properties").exists());

    // The secret the target can't get back (not an env file) keeps the source's worktree,
    // both secrets in it.
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let done = w.src.settle(&id).await;
    assert_eq!(
        done.step,
        MoveStep::Done,
        "{:?} {:?}",
        done.error,
        done.detail
    );
    assert!(!done.kept);
    assert!(
        done.detail
            .as_deref()
            .is_some_and(|d| d.contains("it holds files the move did not carry (1: secrets")),
        "{:?}",
        done.detail
    );
    assert!(w.folder.join(".env").is_file());
    assert!(w.folder.join("config/release.properties").is_file());
    assert!(!w.src.ctx.file(&id, "left").exists());
    lock::clear_moving(&w.sid);
}

/// Cut off by a restart while it restored the checkout's env keys (its record says nothing was
/// written): the journal undoes the first try and the second restores them once; an abort takes
/// it all back out.
#[tokio::test]
async fn restored_env_keys_survive_a_second_try_and_an_abort_undoes_them() {
    let w =
        tree_world_with_env(&[("API_KEY", "VALUE-A-FAKE"), ("OTHER_KEY", "VALUE-B-FAKE")]).await;
    let pack = w.uploaded().await.pack.unwrap();
    let id = w.move_id();
    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack.clone())).unwrap();
    let mut rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    rec.step = MoveStep::Unpacking;
    rec.restored = None;
    w.tgt.ctx.save(&mut rec).unwrap();
    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    let wt = rec.workdir.clone().unwrap();
    let env = std::fs::read_to_string(wt.join(".env")).unwrap();
    assert_eq!(env.matches("VALUE-A-FAKE").count(), 1);
    assert_eq!(env.matches("VALUE-B-FAKE").count(), 1);
    assert_eq!(rec.restored.unwrap().checkout_env.len(), 1);
    target::abort(&w.tgt.ctx, &id).unwrap();
    let gone = w.tgt.settle(&id).await;
    assert_eq!(gone.step, MoveStep::Aborted, "{:?}", gone.error);
    assert!(!wt.exists());
    assert!(!w.tgt.ctx.file(&id, "deps.journal").exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_checkout_env_key_missing_or_different_in_deploy_refuses_before_the_wind_down() {
    for (deploy, said) in [
        (
            [("API_KEY", "VALUE-A-FAKE"), ("UNRELATED", "VALUE-U-FAKE")],
            ".env: OTHER_KEY (missing)",
        ),
        (
            [("API_KEY", "VALUE-A-FAKE"), ("OTHER_KEY", "VALUE-X-FAKE")],
            ".env: OTHER_KEY (different)",
        ),
    ] {
        let w = tree_world_with_env(&deploy).await;
        std::fs::write(
            w.src.fake.join("agents.json"),
            std::fs::read_to_string(w.src.fake.join("agents-idle.json")).unwrap(),
        )
        .unwrap();
        w.start(false);
        let rec = w.src.settle(&w.move_id()).await;
        assert_eq!(rec.step, MoveStep::Failed);
        let err = rec.error.unwrap();
        assert!(err.contains(said), "{err}");
        assert!(err.contains("Bitwarden's Deploy"), "{err}");
        assert!(!err.contains("VALUE-") && !err.contains("API_KEY"), "{err}");
        // Nothing was said to the session, nothing stopped.
        let calls = w.src.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("respawn") || c.starts_with("stop")),
            "{calls:?}"
        );
        lock::clear_moving(&w.sid);
    }
}

#[tokio::test]
async fn a_staged_secret_refuses_before_the_wind_down_and_the_check_says_so() {
    let w =
        tree_world_with_env(&[("API_KEY", "VALUE-A-FAKE"), ("OTHER_KEY", "VALUE-B-FAKE")]).await;
    std::fs::write(
        w.src.fake.join("agents.json"),
        std::fs::read_to_string(w.src.fake.join("agents-idle.json")).unwrap(),
    )
    .unwrap();
    let survey = || {
        check::survey_checkout(
            &check::SurveyPlaces {
                cfg: &w.src.cfg,
                job: None,
                deploy: None,
            },
            &check::SurveyCmd {
                session_id: w.sid.clone(),
                tree: true,
                ..Default::default()
            },
            &w.folder,
        )
    };
    // Untracked: a note says it stays.
    let s = survey();
    assert!(!s.findings.iter().any(|f| f.blocking), "{:?}", s.findings);
    assert!(
        s.findings.iter().any(|f| f
            .text
            .starts_with("stays on this machine, not moved: config/release.properties (")),
        "{:?}",
        s.findings
    );
    git(&w.folder, &["add", "config/release.properties"]);
    let says = |t: &str| t.contains("config/release.properties") && !t.contains("VALUE-");
    assert!(survey()
        .findings
        .iter()
        .any(|f| f.blocking && says(&f.text)));
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(says(&rec.error.unwrap()));
    let calls = w.src.calls();
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("respawn") || c.starts_with("stop")),
        "{calls:?}"
    );
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn a_whole_tree_into_a_main_checkout_keeps_what_it_overwrites_for_an_abort() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    // The mini's main checkout has its own ignored plan.
    write(&w.tgt_repo.join("notes/plan.md"), "the mini's plan\n");
    let rec = w.prepared().await;
    assert!(rec.adopted, "{:?}", rec.detail);
    let read = |rel: &str| std::fs::read_to_string(w.tgt_repo.join(rel)).ok();
    assert_eq!(read("notes/plan.md").as_deref(), Some("the plan\n"));
    assert_eq!(
        read("notes/written.md").as_deref(),
        Some("the session wrote this\n")
    );
    let id = w.move_id();
    abort(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Aborted);
    assert_eq!(read("notes/plan.md").as_deref(), Some("the mini's plan\n"));
    assert_eq!(read("notes/written.md"), None);
    assert_eq!(read("README.md").as_deref(), Some("hello\n"));
    assert_eq!(git(&w.tgt_repo, &["status", "--porcelain"]), "");
    lock::clear_moving(&w.sid);
}

// The commits with git (`move_git_ssh`): fetched over ssh, pushed over ssh, through the git
// remote, and the bundle when nothing else works.

use crate::fleet::proto::GitWay;

/// A [`ship::Ship`] reaching `other` through the `ssh` stand-in, whose `pooltime` there is the
/// script `pooltime` (one that runs what the agent would: [`gitssh::tests::served_by`]).
fn git_ship(w: &World, other: &str, pooltime: &str) -> ship::Ship {
    let bin = w.root.join(format!("git-bin-{other}"));
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [("ssh", gitssh::tests::FAKE_SSH), ("pooltime", pooltime)] {
        crate::test_scripts::script(&bin.join(name), body);
    }
    ship::Ship {
        hosts: ship::Hosts::Fixed(
            vec![crate::fleet::proto::SshHost {
                name: other.into(),
                host_key: crate::fleet::ssh::hostkey::public_from_bytes([7; 32]),
                online: true,
                location: None,
            }],
            "me".into(),
        ),
        exe: bin.join("pooltime"),
        pooltime_home: w.root.join("pooltime-home"),
        ssh: bin.join("ssh"),
        rsync: "rsync".into(),
        env: vec![
            (
                "POOLTIME_BIN".into(),
                bin.join("pooltime").display().to_string(),
            ),
            ("SSH_LOG".into(), bin.join("ssh.log").display().to_string()),
        ],
        pause: Duration::from_millis(10),
    }
}

/// What `other`'s `ssh` stand-in was asked.
fn git_ssh_log(w: &World, other: &str) -> String {
    std::fs::read_to_string(w.root.join(format!("git-bin-{other}/ssh.log"))).unwrap_or_default()
}

/// The target's context with its repo and `ship` set.
fn target_with(w: &World, ship: Option<ship::Ship>) -> Arc<MoveCtx> {
    let c = &w.tgt.ctx;
    let repos = BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]);
    let mut n = MoveCtx::new(
        c.moves.clone(),
        c.link.clone(),
        c.machine.clone(),
        c.state_dir.clone(),
        c.home.clone(),
        c.clone_root.clone(),
        Box::new(move || repos.clone()),
        c.profiles.clone(),
        c.nudge.clone(),
    );
    n.timing = c.timing;
    n.memory_syncs = c.memory_syncs.clone();
    n.ship = ship.map(Arc::new);
    Arc::new(n)
}

/// Unpack the move uploaded as `up` on `tgt`, to its end.
async fn unpack_on(w: &World, tgt: &Arc<MoveCtx>, up: &AgentMove) -> AgentMove {
    target::unpack(tgt, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
    settle_ctx(tgt, &w.move_id()).await
}

/// The refs of the code bundle in the pack read into `into`.
fn bundle_heads(w: &World, into: &Path) -> String {
    git(
        &w.repo,
        &[
            "bundle",
            "list-heads",
            into.join("code.bundle").to_str().unwrap(),
        ],
    )
}

/// What the server does when the target `tgt` waits for move `id`'s commits on the git remote
/// (`git_ask`): asks the source, and passes its answer on. Its answer, once given.
fn answer_asks(
    w: &World,
    tgt: &Arc<MoveCtx>,
    id: &str,
) -> tokio::task::JoinHandle<Option<crate::fleet::proto::GitPushed>> {
    let (src, tgt, id) = (w.src.ctx.clone(), tgt.clone(), id.to_owned());
    tokio::spawn(async move {
        for _ in 0..600 {
            if tgt.moves.get(&id).is_some_and(|r| r.git_ask) {
                source::git_push(&src, &id).unwrap();
                for _ in 0..600 {
                    if let Some(a) = src.moves.get(&id).and_then(|r| r.git_pushed) {
                        target::git_pushed(&tgt, &id, &a).unwrap();
                        return Some(a);
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                return None;
            }
            if tgt
                .moves
                .get(&id)
                .is_some_and(|r| r.finished() || r.step == MoveStep::Prepared)
            {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        None
    })
}

fn origin(w: &World) -> PathBuf {
    w.root.join("origin.git")
}

fn temp_branches(w: &World) -> String {
    git(
        &origin(w),
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads/pooltime/",
        ],
    )
}

/// The moved worktree holds the session's commit and its work in progress.
fn moved_whole(rec: &AgentMove) {
    let wt = rec.workdir.clone().unwrap();
    assert_eq!(
        std::fs::read_to_string(wt.join("src/lib.rs")).unwrap(),
        "fn a() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("README.md")).unwrap(),
        "hello, moved\n"
    );
    assert!(wt.join("new.txt").is_file());
}

#[tokio::test]
async fn git_the_target_fetches_the_commits_from_the_source_over_ssh() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.git_first(GitWay::Fetch);
    let up = w.uploaded().await;
    let id = w.move_id();
    let code = up.code.clone().unwrap();
    let pinned = format!("refs/pooltime/moving/{}/{id}", w.sid);
    assert_eq!(code.wip_ref.as_deref(), Some(pinned.as_str()));
    let said = up.detail.clone().unwrap_or_default();
    assert!(
        said.contains("mini-1 fetches the commits from here over ssh; they are in the pack too"),
        "{said}"
    );
    // Nothing on the remote; the session's commit is on no remote, so the pack carries the
    // commits' bundle too, the safety net.
    assert_eq!(temp_branches(&w), "");
    assert!(up.git_bundle);
    let (m, into) = uploaded_pack(&w, &up, "git-fetch-pack");
    assert_eq!(m.extra.git, Some(GitWay::Fetch));
    let heads = bundle_heads(&w, &into);
    assert!(heads.contains(&pinned), "{heads}");
    assert!(heads.contains(&code.head), "{heads}");

    let serve = gitssh::upload_pack(&w.src.ctx.state_dir, &id).unwrap();
    let pooltime = gitssh::tests::served_by(&serve, gitssh::UPLOAD_PACK);
    let tgt = target_with(&w, Some(git_ship(&w, "laptop", &pooltime)));
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    let log = git_ssh_log(&w, "laptop");
    assert!(log.contains("laptop.pooltime"), "{log}");
    assert!(log.contains("agent move-git upload-pack"), "{log}");
    assert_eq!(
        git(&w.tgt_repo, &["rev-parse", &gitssh::incoming_head(&id)]),
        code.wip.clone().unwrap()
    );
    assert!(!tgt.file(&id, "gitssh").exists());

    // The source's cleanup drops the pinned ref.
    source::finish(&w.src.ctx, &id).unwrap();
    let done = w.src.settle(&id).await;
    assert_eq!(done.step, MoveStep::Done, "{:?}", done.error);
    assert_eq!(git(&w.repo, &["for-each-ref", "refs/pooltime/moving/"]), "");
}

#[tokio::test]
async fn git_the_source_pushes_into_the_target_when_it_cannot_fetch() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.git_first(GitWay::Push);
    let id = w.move_id();
    let repos = BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]);
    let serve = gitssh::receive_pack(&w.tgt.ctx.state_dir, &repos, "app", &id).unwrap();
    let pooltime = gitssh::tests::served_by(&serve, gitssh::RECEIVE_PACK);
    let src = shipping(&w.src, Some(git_ship(&w, "mini-1", &pooltime)));
    source::start(
        &src,
        "default",
        StartCmd {
            move_id: id.clone(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: true,
            rsync: false,
            tree: true,
            git: w.git_plan(),
        },
    )
    .unwrap();
    let up = settle_ctx(&src, &id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    let said = up.detail.clone().unwrap_or_default();
    assert!(said.contains("commits pushed to mini-1 over ssh"), "{said}");
    let log = git_ssh_log(&w, "mini-1");
    assert!(
        log.contains("agent move-git receive-pack --repo app"),
        "{log}"
    );
    let code = up.code.clone().unwrap();
    assert_eq!(
        git(&w.tgt_repo, &["rev-parse", &gitssh::incoming_head(&id)]),
        code.wip.clone().unwrap()
    );
    assert_eq!(temp_branches(&w), "");
    assert!(!src.file(&id, "gitssh").exists());
    // The target needs no ssh: the commits are there.
    let tgt = target_with(&w, None);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    // The push's note and hook went with the unpack.
    assert!(!tgt.file(&id, gitssh::MARK).exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_no_ssh_the_bundle_carries_the_commits_and_nothing_is_published() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // No ssh either way: the pack's bundle carries the commits, the remote gets nothing.
    w.git_first(GitWay::Push);
    let up = w.uploaded().await;
    let id = w.move_id();
    let said = up.detail.clone().unwrap_or_default();
    assert!(said.contains("the commits go in the pack"), "{said}");
    assert!(said.contains("ssh is not set up here"), "{said}");
    assert!(up.git_bundle);
    assert_eq!(temp_branches(&w), "");
    let tgt = target_with(&w, None);
    let asks = answer_asks(&w, &tgt, &id);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    assert_eq!(
        asks.await.unwrap(),
        None,
        "the source was asked for the remote"
    );
    assert_eq!(
        git(
            &origin(&w),
            &["for-each-ref", "--format=%(refname)", "refs/heads/"]
        ),
        "refs/heads/main"
    );
    lock::clear_moving(&w.sid);
}

/// Two unpushed commits, the source's view of the remote's `main` (a stale one) at the first:
/// its bundle is cut there, at a commit neither the target nor the remote has.
fn stale_base(w: &World) {
    for name in ["first.txt", "second.txt"] {
        write(&w.folder.join(name), name);
        git(&w.folder, &["add", name]);
        git(&w.folder, &["commit", "-qm", name]);
        if name == "first.txt" {
            let first = git(&w.folder, &["rev-parse", "HEAD"]);
            git(&w.repo, &["update-ref", "refs/remotes/origin/main", &first]);
            git(
                &w.repo,
                &[
                    "symbolic-ref",
                    "refs/remotes/origin/HEAD",
                    "refs/remotes/origin/main",
                ],
            );
        }
    }
}

#[tokio::test]
async fn git_no_push_when_the_commit_is_on_the_remote_already() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    git(&w.folder, &["push", "-q", "origin", "worktree-feat"]);
    git(&w.folder, &["fetch", "-q", "origin"]);
    w.git_first(GitWay::Remote);
    let up = w.uploaded().await;
    let said = up.detail.clone().unwrap_or_default();
    assert!(
        said.contains("the commits are on the git remote already"),
        "{said}"
    );
    assert_eq!(temp_branches(&w), "");
    // `git ls-remote` showed it there: the pack carries only the work in progress.
    assert!(!up.git_bundle);
    let (_, into) = uploaded_pack(&w, &up, "git-remote-pack");
    let heads = bundle_heads(&w, &into);
    assert_eq!(heads.lines().count(), 1, "{heads}");
    assert!(heads.contains("refs/pooltime/moving/"), "{heads}");
    let tgt = target_with(&w, None);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_ssh_failing_and_no_remote_the_target_takes_the_bundle() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let gone = w.root.join("gone.git");
    git(
        &w.repo,
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    );
    w.git_first(GitWay::Fetch);
    let up = w.uploaded().await;
    assert!(up.git_bundle);
    let (m, _) = uploaded_pack(&w, &up, "git-bundle-pack");
    assert_eq!(m.extra.git, Some(GitWay::Fetch));
    // The target can't reach the source, and no remote of its own is the source's: the pack's
    // bundle, with no ask.
    let tgt = target_with(&w, None);
    let asks = answer_asks(&w, &tgt, &w.move_id());
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    assert_eq!(asks.await.unwrap(), None);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_the_check_found_no_way_the_commits_go_in_the_pack() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.git_first(GitWay::Pack);
    let up = w.uploaded().await;
    assert!(up.git_bundle);
    let said = up.detail.clone().unwrap_or_default();
    assert!(said.contains("the commits go in the pack"), "{said}");
    assert_eq!(temp_branches(&w), "");
    let tgt = target_with(&w, None);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_ssh_failing_and_the_bundle_not_applying_the_source_pushes_the_temporary_branch() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    stale_base(&w);
    w.git_first(GitWay::Fetch);
    let up = w.uploaded().await;
    let id = w.move_id();
    assert!(up.git_bundle);
    assert_eq!(temp_branches(&w), "");
    // The check said ssh works, but it fails now, and the pack's bundle doesn't apply on the
    // target: it asks for the remote (through the server), the source pushes the temporary
    // branch, the target fetches it.
    let tgt = target_with(&w, None);
    let asks = answer_asks(&w, &tgt, &id);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert!(!rec.git_ask);
    let wt = rec.workdir.clone().unwrap();
    assert!(wt.join("second.txt").is_file() && wt.join("README.md").is_file());
    let answer = asks.await.unwrap().expect("asked and answered");
    assert_eq!(answer.how, crate::fleet::proto::GitRemote::Pushed);
    // Fetched from the temporary branch (its ref kept for the move), and deleted there.
    assert_ne!(
        git(
            &w.tgt_repo,
            &[
                "for-each-ref",
                &format!("refs/pooltime/incoming/{id}/remote")
            ]
        ),
        ""
    );
    assert_eq!(temp_branches(&w), "");
    assert!(!tgt.file(&id, "gitanswer").exists());
    // Asked again (a resend): answered from the record, no second push.
    source::git_push(&w.src.ctx, &id).unwrap();
    source::finish(&w.src.ctx, &id).unwrap();
    let done = w.src.settle(&id).await;
    assert_eq!(done.step, MoveStep::Done, "{:?}", done.error);
    assert!(!w
        .src
        .ctx
        .state_dir
        .join("moves/temp-branches.ledger")
        .exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_a_bundle_too_big_for_the_pack_goes_with_git_alone() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // An unpushed commit with a file that doesn't compress, bigger than the pack may be here.
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let noise: Vec<u8> = (0..1_000_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    std::fs::write(w.folder.join("noise.bin"), &noise).unwrap();
    git(&w.folder, &["add", "noise.bin"]);
    git(&w.folder, &["commit", "-qm", "noise"]);
    w.git_first(GitWay::Fetch);
    let mut ctx = clone_ctx(&w.src.ctx);
    ctx.timing.pack_max = 600_000;
    let src = Arc::new(ctx);
    let id = w.move_id();
    source::start(
        &src,
        "default",
        StartCmd {
            move_id: id.clone(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: true,
            rsync: false,
            tree: true,
            git: w.git_plan(),
        },
    )
    .unwrap();
    let up = settle_ctx(&src, &id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    // Only the work in progress went in the pack.
    assert!(!up.git_bundle);
    let said = up.detail.clone().unwrap_or_default();
    assert!(
        said.contains("mini-1 fetches the commits from here over ssh")
            && !said.contains("pack too"),
        "{said}"
    );
    let (_, into) = uploaded_pack(&w, &up, "git-too-big-pack");
    let heads = bundle_heads(&w, &into);
    assert_eq!(heads.lines().count(), 1, "{heads}");
    // The target can't reach the source and has no bundle: the remote, asked for.
    let tgt = target_with(&w, None);
    let asks = answer_asks(&w, &tgt, &id);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    moved_whole(&rec);
    assert!(rec.workdir.clone().unwrap().join("noise.bin").is_file());
    let answer = asks.await.unwrap().expect("asked and answered");
    assert_eq!(answer.how, crate::fleet::proto::GitRemote::Pushed);
    assert_eq!(temp_branches(&w), "");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_an_abort_during_a_slow_push_deletes_the_branch_once_it_lands() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.git_first(GitWay::Fetch);
    let up = w.uploaded().await;
    assert_eq!(up.step, MoveStep::Uploaded);
    let id = w.move_id();
    // The remote holds a push (not a delete) until the gate opens, and notes one that landed.
    let (gate, landed) = (w.root.join("gate"), w.root.join("landed"));
    let hooks = origin(&w).join("hooks");
    for (name, body) in [
        (
            "pre-receive",
            format!(
                "#!/bin/sh\nwhile read old new ref; do\n  case \"$new\" in\n    0000000000000000000000000000000000000000) ;;\n    *) while [ ! -f '{}' ]; do sleep 0.05; done ;;\n  esac\ndone\n",
                gate.display()
            ),
        ),
        (
            "post-receive",
            format!(
                "#!/bin/sh\nwhile read old new ref; do\n  case \"$new\" in\n    0000000000000000000000000000000000000000) ;;\n    *) touch '{}' ;;\n  esac\ndone\n",
                landed.display()
            ),
        ),
    ] {
        crate::test_scripts::script(&hooks.join(name), body);
    }
    // The target asked; the source's push hangs on the remote.
    source::git_push(&w.src.ctx, &id).unwrap();
    let ledger = w.src.ctx.state_dir.join("moves/temp-branches.ledger");
    let began = std::time::Instant::now();
    while !ledger.exists() {
        assert!(began.elapsed() < Duration::from_secs(10), "no ledger entry");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Given up meanwhile: its sweep finds nothing yet, and keeps the entry of the push.
    abort(&w.src.ctx, &id).unwrap();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Aborted);
    assert!(ledger.exists(), "the entry of a push under way was dropped");
    assert_eq!(temp_branches(&w), "");
    assert!(!landed.exists());
    // The push lands late: it sweeps its own branch, and the entry goes only once it is gone.
    std::fs::write(&gate, "").unwrap();
    let began = std::time::Instant::now();
    while ledger.exists() {
        assert!(began.elapsed() < Duration::from_secs(15), "never swept");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(landed.exists(), "the push never landed");
    assert_eq!(temp_branches(&w), "");
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_a_failed_fetch_fails_the_unpack_and_leaves_nothing() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    // On the remote when packed (no bundle of the commits), gone from it since.
    git(&w.folder, &["push", "-q", "origin", "worktree-feat"]);
    w.git_first(GitWay::Fetch);
    let up = w.uploaded().await;
    assert!(!up.git_bundle);
    git(
        &origin(&w),
        &["update-ref", "-d", "refs/heads/worktree-feat"],
    );
    let id = w.move_id();
    // The target can't reach the source, the remote hasn't it, and the source can't push.
    let tgt = target_with(&w, None);
    let failed = crate::fleet::proto::GitPushed {
        how: crate::fleet::proto::GitRemote::Failed,
        note: Some("the git remote takes no push".into()),
    };
    let (t2, id2) = (tgt.clone(), id.clone());
    let answer = tokio::spawn(async move {
        while !t2
            .moves
            .get(&id2)
            .is_some_and(|r| r.git_ask || r.finished())
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = target::git_pushed(&t2, &id2, &failed);
    });
    let rec = unpack_on(&w, &tgt, &up).await;
    answer.await.unwrap();
    assert_eq!(rec.step, MoveStep::Failed);
    let err = rec.error.clone().unwrap();
    assert!(err.contains("the session's commits did not come"), "{err}");
    assert!(err.contains("the git remote takes no push"), "{err}");
    assert_eq!(
        git(&w.tgt_repo, &["for-each-ref", "refs/pooltime/incoming/"]),
        ""
    );
    assert_eq!(rec.incoming_repo, None);
    assert!(!rec.git_ask);
    assert!(!tgt.file(&id, "gitanswer").exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_an_abort_removes_the_temporary_branch_the_pinned_ref_and_the_incoming_refs() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.git_first(GitWay::Remote);
    let up = w.uploaded().await;
    let id = w.move_id();
    // The target gave up after it took the commits: its refs go.
    let tgt = target_with(&w, None);
    let rec = unpack_on(&w, &tgt, &up).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert_ne!(
        git(&w.tgt_repo, &["for-each-ref", "refs/pooltime/incoming/"]),
        ""
    );
    abort(&tgt, &id).unwrap();
    assert_eq!(settle_ctx(&tgt, &id).await.step, MoveStep::Aborted);
    assert_eq!(
        git(&w.tgt_repo, &["for-each-ref", "refs/pooltime/incoming/"]),
        ""
    );
    // The source's abort: the pinned ref goes, and the temporary branch it pushed (when the
    // target asked, say).
    let head = up.code.clone().unwrap().head;
    gitssh::push_temp(&w.src.ctx.state_dir, &w.folder, "origin", &head, &id).unwrap();
    assert_ne!(temp_branches(&w), "");
    abort(&w.src.ctx, &id).unwrap();
    assert_eq!(w.src.settle(&id).await.step, MoveStep::Aborted);
    assert_eq!(temp_branches(&w), "");
    assert_eq!(git(&w.repo, &["for-each-ref", "refs/pooltime/moving/"]), "");
    assert!(!w
        .src
        .ctx
        .state_dir
        .join("moves/temp-branches.ledger")
        .exists());
    lock::clear_moving(&w.sid);
}

#[tokio::test]
async fn git_the_check_says_which_way_the_commits_go() {
    use crate::fleet::proto::{CheckKind, GitRoutes};
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let id = w.move_id();
    let routes = GitRoutes {
        fetch: true,
        push: true,
    };
    // The source has no ssh: it can't push to the target, but the remote takes a push.
    let survey = check::survey_once(
        &w.src.ctx,
        "default",
        &id,
        check::SurveyCmd {
            move_id: id.clone(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            tree: true,
            git: Some(routes),
            ..Default::default()
        },
    )
    .await;
    let g = survey.git.clone().expect("the git ways surveyed");
    assert_eq!(g.push_ssh, Some(false));
    assert!(!g.on_remote);
    assert_eq!(g.remote_push, Some(true), "{:?}", g.why);
    // The dry run pushed nothing.
    assert_eq!(temp_branches(&w), "");

    let finding = |tgt: Arc<MoveCtx>, survey: crate::fleet::proto::MoveSurvey| {
        let id = id.clone();
        async move {
            let found = check::check_once(
                &tgt,
                &id,
                check::CheckCmd {
                    move_id: id.clone(),
                    session_id: "s".into(),
                    from: "laptop".into(),
                    repo: Some("app".into()),
                    survey: Some(survey),
                    tree: true,
                    git: Some(routes),
                    ..Default::default()
                },
            )
            .await;
            found
                .into_iter()
                .find(|f| f.kind == CheckKind::GitPath)
                .expect("a git finding")
        }
    };
    // The target reaches the source: it fetches.
    let answers = "#!/bin/sh\n[ \"$1 $2 $3\" = \"agent move-git probe\" ] || exit 2\necho 'pooltime move-git: ok (git)'\n";
    let tgt = target_with(&w, Some(git_ship(&w, "laptop", answers)));
    let f = finding(tgt, survey.clone()).await;
    assert_eq!((f.way, f.blocking), (Some(GitWay::Fetch), false), "{f:?}");
    assert!(git_ssh_log(&w, "laptop").contains("agent move-git probe"));
    // It can't (an older pooltime there): through the remote, saying why.
    let old = "#!/bin/sh\necho \"error: unrecognized subcommand 'move-git'\" >&2\nexit 2\n";
    let tgt = target_with(&w, Some(git_ship(&w, "laptop", old)));
    let f = finding(tgt, survey.clone()).await;
    assert_eq!((f.way, f.blocking), (Some(GitWay::Remote), false), "{f:?}");
    assert!(
        f.text.contains("can't serve a move's commits"),
        "{}",
        f.text
    );
    // And no remote takes a push either: not refused, the commits go in the pack.
    let mut none = survey.clone();
    let g = none.git.as_mut().unwrap();
    g.remote_push = Some(false);
    let tgt = target_with(&w, None);
    let f = finding(tgt, none).await;
    assert_eq!((f.way, f.blocking), (Some(GitWay::Pack), false), "{f:?}");
    assert!(
        f.text.contains("the session's commits will go in the pack"),
        "{}",
        f.text
    );
}

// A session whose conversation runs under another id than its first (`/clear`, a resume or a
// compaction gave its job a new `resumeSessionId`): #342.

/// The session on `m` in `folder` now runs the conversation `now`, a new one holding `said`
/// (its first transcript, if there is one, stays as it was): the job file, the listing and the
/// transcript as Claude Code leaves them after `/clear`.
fn runs_now(w: &World, m: &Machine, folder: &Path, now: &str, said: &str) -> PathBuf {
    let t = m
        .cfg
        .join("projects")
        .join(conversation::slug(folder))
        .join(format!("{now}.jsonl"));
    let row = json!({"type": "user", "uuid": format!("u-{now}"), "sessionId": now, "cwd": folder,
        "timestamp": "2026-12-21T10:00:00.000Z", "message": {"role": "user", "content": said}});
    write(&t, &format!("{row}\n"));
    let state = m.cfg.join("jobs").join(&w.job).join("state.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    v["resumeSessionId"] = json!(now);
    v["linkScanPath"] = json!(t);
    write(&state, &v.to_string());
    std::fs::write(m.fake.join("transcript-now"), t.display().to_string()).unwrap();
    // Listed under the conversation it runs while it runs, under its first id once stopped.
    let row = |id: &str, pid: Option<u32>| {
        json!([{"id": w.job, "sessionId": id, "name": "feat work", "cwd": folder,
            "kind": "background", "state": "done", "pid": pid,
            "status": pid.map(|_| "idle")}])
        .to_string()
    };
    std::fs::write(m.fake.join("agents.json"), row(now, Some(4242))).unwrap();
    std::fs::write(m.fake.join("agents-idle.json"), row(now, Some(4242))).unwrap();
    std::fs::write(m.fake.join("agents-stopped.json"), row(&w.sid, None)).unwrap();
    let _ = std::fs::remove_file(m.fake.join("stopped"));
    t
}

/// Move the session all the way from `from` to `to`: the target's record.
async fn move_all(w: &World, id: &str, from: &Machine, to: &Machine) -> AgentMove {
    let (f, t) = (from.ctx.machine.clone(), to.ctx.machine.clone());
    source::start(
        &from.ctx,
        "default",
        StartCmd {
            move_id: id.into(),
            session_id: w.sid.clone(),
            to: t,
            force: true,
            rsync: false,
            tree: true,
            git: w.git_plan(),
        },
    )
    .unwrap();
    let up = from.settle(id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    target::unpack(
        &to.ctx,
        UnpackCmd {
            move_id: id.into(),
            from: f,
            profile: Some("default".into()),
            ..w.unpack_cmd(up.pack.unwrap())
        },
    )
    .unwrap();
    let rec = to.settle(id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    target::go(&to.ctx, id).unwrap();
    let rec = to.settle(id).await;
    assert_eq!(rec.step, MoveStep::Running, "{:?}", rec.error);
    source::finish(&from.ctx, id).unwrap();
    let done = from.settle(id).await;
    assert_eq!(done.step, MoveStep::Done, "{:?}", done.error);
    assert!(!done.kept, "{:?}", done.detail);
    assert_eq!(lock::moving_to(&w.sid), None);
    rec
}

/// The session's transcript under its first id in `m`'s profile, for the folder `folder`.
fn transcript_in(w: &World, m: &Machine, folder: &Path) -> PathBuf {
    m.cfg
        .join("projects")
        .join(conversation::slug(folder))
        .join(format!("{}.jsonl", w.sid))
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

#[tokio::test]
async fn a_session_running_a_later_conversation_moves_on_and_back_home_with_it() {
    let w = World::new(false, false, Duration::from_secs(20)).await;
    let now = format!(
        "{}-aaaa-4222-8333-444455556666",
        w.sid[..8].replace("d71e", "beef")
    );
    let first = read(&w.transcript());
    let t = runs_now(&w, &w.src, &w.folder, &now, "after the clear");
    let slug_dir = t.parent().unwrap();
    // What Claude Code keeps beside each conversation.
    write(&slug_dir.join(&now).join("tool-results/n.txt"), "now's\n");
    write(
        &slug_dir.join(&w.sid).join("tool-results/f.txt"),
        "first's\n",
    );
    let hist = w.src.cfg.join("file-history");
    write(&hist.join(&now).join("aa@v1"), "now's copy\n");
    write(&hist.join(&w.sid).join("aa@v1"), "first's copy\n");
    write(&hist.join(&w.sid).join("bb@v1"), "first's other\n");
    write(
        &w.src.cfg.join("tasks").join(&now).join("1.json"),
        "{\"now\":1}",
    );
    write(&w.src.cfg.join("tasks").join(&w.sid).join("2.json"), "{}");
    // A durable schedule made by each.
    write(
        &w.folder.join(".claude/scheduled_tasks.json"),
        &json!({"tasks": [
            {"id": "c1", "cron": "0 9 * * *", "prompt": "a", "createdBySessionId": w.sid, "recurring": true},
            {"id": "c2", "cron": "0 10 * * *", "prompt": "other's", "createdBySessionId": "someone-else"},
            {"id": "c3", "cron": "0 11 * * *", "prompt": "b", "createdBySessionId": now, "recurring": true}
        ]})
        .to_string(),
    );

    let rec = move_all(&w, "m00000000000000a1", &w.src, &w.tgt).await;
    // The same job and session id there, running the conversation it ran here.
    assert_eq!(rec.job_id.as_deref(), Some(w.job.as_str()));
    let there = rec.workdir.clone().unwrap();
    let moved = transcript_in(&w, &w.tgt, &there);
    assert!(read(&moved).contains("after the clear"));
    assert!(
        !read(&moved).contains("work on it"),
        "the first conversation"
    );
    let calls = w.tgt.calls();
    assert!(
        calls
            .iter()
            .any(|c| c.starts_with(&format!("--bg --resume {}", w.sid))),
        "{calls:?}"
    );
    // With what belongs to it, and what the first one had besides.
    let side = moved.with_extension("").join("tool-results");
    assert_eq!(read(&side.join("n.txt")), "now's\n");
    assert_eq!(read(&side.join("f.txt")), "first's\n");
    let hist = w.tgt.cfg.join("file-history").join(&w.sid);
    assert_eq!(read(&hist.join("aa@v1")), "now's copy\n");
    assert_eq!(read(&hist.join("bb@v1")), "first's other\n");
    // One list of tasks: the current one.
    let tasks = w.tgt.cfg.join("tasks").join(&w.sid);
    assert!(tasks.join("1.json").is_file());
    assert!(!tasks.join("2.json").exists());
    let crons = read(&there.join(".claude/scheduled_tasks.json"));
    let crons: serde_json::Value = serde_json::from_str(&crons).unwrap();
    let mine: Vec<(&str, &str)> = crons["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["id"] != "c2")
        .map(|t| {
            (
                t["id"].as_str().unwrap(),
                t["createdBySessionId"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(mine, [("c1", w.sid.as_str()), ("c3", w.sid.as_str())]);
    let left = read(&w.folder.join(".claude/scheduled_tasks.json"));
    assert!(
        left.contains("c2") && !left.contains("c1") && !left.contains("c3"),
        "{left}"
    );
    // Either id finds it there.
    use crate::fleet::claude::peek::canonical_session;
    assert_eq!(
        canonical_session(&w.tgt.cfg, &w.sid).as_deref(),
        Some(w.sid.as_str())
    );
    assert_eq!(
        canonical_session(&w.tgt.cfg, &now).as_deref(),
        Some(w.sid.as_str())
    );
    // The first conversation, which the session had left, stays here as it was.
    assert_eq!(read(&w.transcript()), first);

    // Cleared again there, then moved back: into the checkout it left.
    let again = now.replace("beef", "cafe");
    runs_now(&w, &w.tgt, &there, &again, "after the second clear");
    let back = move_all(&w, "m00000000000000a2", &w.tgt, &w.src).await;
    assert!(back.home.is_some(), "not back home: {:?}", back.detail);
    assert_eq!(back.workdir.as_deref(), Some(w.folder.as_path()));
    let home = transcript_in(&w, &w.src, &w.folder);
    assert!(read(&home).contains("after the second clear"));
    for id in [&w.sid, &now, &again] {
        assert_eq!(
            canonical_session(&w.src.cfg, id).as_deref(),
            Some(w.sid.as_str()),
            "{id}"
        );
    }
    // The first conversation was under that name: kept, never written over.
    let kept = std::fs::read_dir(home.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl") && *p != home)
        .any(|p| read(&p) == first);
    assert!(kept, "the first conversation is lost");
    // With its own tasks and rewind copies, none of them mixed into the session's.
    let cfg = &w.src.cfg;
    let tasks = |id: &str| cfg.join("tasks").join(id);
    assert!(tasks(&w.sid).join("1.json").is_file());
    assert!(!tasks(&w.sid).join("2.json").exists());
    let id = back.aside.clone().unwrap().id;
    assert!(tasks(&id).join("2.json").is_file());
    let hist = cfg.join("file-history");
    assert_eq!(read(&hist.join(&w.sid).join("aa@v1")), "now's copy\n");
    assert_eq!(read(&hist.join(&id).join("aa@v1")), "first's copy\n");

    // And away once more, with nothing cleared since.
    let run = json!([{"id": w.job, "sessionId": w.sid, "name": "feat work", "cwd": w.folder,
        "kind": "background", "state": "done", "pid": 4242, "status": "idle"}]);
    std::fs::write(w.src.fake.join("agents.json"), run.to_string()).unwrap();
    let _ = std::fs::remove_file(w.src.fake.join("stopped"));
    let rec = move_all(&w, "m00000000000000a3", &w.src, &w.tgt).await;
    let moved = transcript_in(&w, &w.tgt, &rec.workdir.unwrap());
    assert!(read(&moved).contains("after the second clear"));
    assert_eq!(
        canonical_session(&w.tgt.cfg, &now).as_deref(),
        Some(w.sid.as_str())
    );
}

/// The conversation it runs now has no transcript here: refused before it is told anything, by
/// the check and by the start, though its first one is here.
#[tokio::test]
async fn a_conversation_without_its_transcript_is_refused_and_never_swapped_for_the_first() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    let now = w.sid.replace("d71e", "beef");
    let t = runs_now(&w, &w.src, &w.folder, &now, "x");
    std::fs::remove_file(&t).unwrap();
    let survey = check::survey_once(
        &w.src.ctx,
        "default",
        "m0123456789abcdef",
        check::SurveyCmd {
            move_id: "m0123456789abcdef".into(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            tree: true,
            git: Some(crate::fleet::proto::GitRoutes {
                fetch: false,
                push: false,
            }),
            ..Default::default()
        },
    )
    .await;
    let why = "the transcript of the conversation the session runs now (beef";
    assert!(
        survey
            .findings
            .iter()
            .any(|f| f.blocking && f.text.starts_with(why)),
        "{:?}",
        survey.findings
    );
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(rec.error.clone().unwrap().contains(why), "{:?}", rec.error);
    assert!(!rec.wind_down_sent);
    assert!(w.src.calls().is_empty(), "{:?}", w.src.calls());

    // A job file that can't be read says nothing of which one it runs: refused as well.
    let state = w.src.cfg.join("jobs").join(&w.job).join("state.json");
    std::fs::write(&state, r#"{"sessionId": "d7"#).unwrap();
    let e = conversation::Ids::of(&w.src.cfg, Some(&w.job), &w.sid).unwrap_err();
    assert!(e.to_string().contains("can't be read"), "{e:#}");
}

/// The session goes on to another conversation while it winds down: its handover is read there,
/// not taken from an older one copied into it, and that conversation is the one that moves.
#[tokio::test]
async fn a_conversation_that_changes_while_it_winds_down_is_followed() {
    let w = World::new(true, true, Duration::from_secs(20)).await;
    let next = w.sid.replace("d71e", "beef");
    let t = w.transcript().with_file_name(format!("{next}.jsonl"));
    let row = |kind: &str, at: &str, content: serde_json::Value| {
        json!({"type": kind, "uuid": format!("{kind}-{at}"), "timestamp": at,
            "message": {"role": kind, "content": content}})
    };
    let old = "2020-01-01T00:00:00.000Z";
    let new = "2099-01-01T00:00:00.000Z";
    let text = |s: &str| json!([{"type": "text", "text": s}]);
    let ready = w.src.fake.join("next.jsonl");
    let rows = [
        row("user", old, json!(source::WIND_DOWN)),
        row("assistant", old, text("Handover: an earlier move's")),
    ];
    write(
        &ready,
        &rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    );
    let answer = [
        row("user", new, json!(source::WIND_DOWN)),
        row("assistant", new, text("Handover: this one")),
    ];
    std::fs::write(
        w.src.fake.join("answer"),
        answer.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    // What the restart that delivers the message does first.
    let state = w.src.cfg.join("jobs").join(&w.job).join("state.json");
    std::fs::write(
        w.src.fake.join("clear-first"),
        format!(
            "cp '{0}' '{1}'; printf %s '{1}' > '{2}'\n\
             sed 's/\"sessionId\"/\"resumeSessionId\":\"{3}\",\"sessionId\"/' '{4}' > '{4}.t' && mv '{4}.t' '{4}'\n",
            ready.display(),
            t.display(),
            w.src.fake.join("transcript-now").display(),
            next,
            state.display(),
        ),
    )
    .unwrap();
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
    assert_eq!(rec.handover.as_deref(), Some("Handover: this one"));
    let (m, dir) = uploaded_pack(&w, &rec, "seen");
    assert_eq!(m.extra.conversation_id.as_deref(), Some(next.as_str()));
    assert_eq!(m.extra.other_ids, [next]);
    let packed = read(&dir.join(format!("conversation/projects/{}.jsonl", w.sid)));
    assert!(packed.contains("Handover: this one"));
    lock::clear_moving(&w.sid);
}

/// A source that doesn't say which conversation it packed may have packed an old one: refused
/// before the commit. And an abort gives a conversation kept aside its name back.
#[tokio::test]
async fn a_source_that_cannot_tell_the_conversation_is_refused_and_an_abort_puts_one_kept_back() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let up = w.uploaded().await;
    let (_, dir) = uploaded_pack(&w, &up, "older");
    let mut m: serde_json::Value = serde_json::from_str(&read(&dir.join("manifest.json"))).unwrap();
    m.as_object_mut()
        .unwrap()
        .remove("conversation_id")
        .unwrap();
    std::fs::write(dir.join("manifest.json"), m.to_string()).unwrap();
    let out = w.root.join("older.tar.zst");
    let enc = zstd::Encoder::new(std::fs::File::create(&out).unwrap(), 3).unwrap();
    let mut tar = tar::Builder::new(enc);
    tar.append_path_with_name(dir.join("manifest.json"), "manifest.json")
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    let pack = upload(&w, &out).await;
    let mut cmd = w.unpack_cmd(pack);
    cmd.move_id = up.id.clone();
    target::unpack(&w.tgt.ctx, cmd).unwrap();
    let rec = w.tgt.settle(&up.id).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(
        rec.error
            .clone()
            .unwrap()
            .contains("laptop needs a newer pooltime"),
        "{:?}",
        rec.error
    );
    assert!(w.tgt.calls().is_empty());
    lock::clear_moving(&w.sid);

    let w = World::new(true, false, Duration::from_secs(20)).await;
    let there = transcript_in(&w, &w.tgt, &w.tgt_repo.join(".claude/worktrees/feat"));
    let other = "{\"type\":\"user\",\"uuid\":\"another\"}\n";
    write(&there, other);
    let rec = w.prepared().await;
    let aside = rec.aside.clone().expect("kept aside");
    let kept = there.with_file_name(format!("{}.jsonl", aside.id));
    assert_eq!(read(&kept), other);
    assert!(read(&there).contains("work on it"));
    abort(&w.tgt.ctx, &w.move_id()).unwrap();
    assert_eq!(w.tgt.settle(&w.move_id()).await.step, MoveStep::Aborted);
    assert_eq!(read(&there), other);
    assert!(!kept.exists());
    // Cut off by a restart after it was put back, before the end: the record as the undo saved
    // it (the installed files forgotten) does it again, and takes nothing.
    let mut cut = rec.clone();
    cut.step = MoveStep::Aborting;
    cut.installed = Vec::new();
    w.tgt.ctx.moves.put(&cut).unwrap();
    abort(&w.tgt.ctx, &w.move_id()).unwrap();
    assert_eq!(w.tgt.settle(&w.move_id()).await.step, MoveStep::Aborted);
    assert_eq!(read(&there), other);
    lock::clear_moving(&w.sid);
}
