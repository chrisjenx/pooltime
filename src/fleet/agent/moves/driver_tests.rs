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

/// Each world gets its own session (the moving marker is per process).
static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

const CHUNK: u64 = 1024;

/// A fake `claude`: logs `cwd|args`, lists the session as `agents.json` says (without a process
/// once stopped), answers a reply's restart with `answer` (then lists it idle), refuses `rm` once
/// when `refuse-rm` exists, keeps a dirty worktree named in `rm-worktree` as Claude Code does, and resumes as `$FAKE_JOB` (else the session's own job).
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
      cat "$FAKE_DIR/answer" >> "$FAKE_TRANSCRIPT"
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
    rm -rf "$FAKE_CFG/jobs/$2"
    echo "removed $2" ;;
  --bg)
    job="${FAKE_JOB:-$(echo "$3" | cut -c1-8)}"
    mkdir -p "$FAKE_CFG/jobs/$job"
    if [ -n "$FAKE_CRON" ]; then
      printf '{"sessionId":"%s","cwd":"%s","inFlight":{"tasks":1,"kinds":["session_cron"]}}' "$3" "$PWD" > "$FAKE_CFG/jobs/$job/state.json"
    else
      printf '{"sessionId":"%s","cwd":"%s"}' "$3" "$PWD" > "$FAKE_CFG/jobs/$job/state.json"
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
    let mut cli = ClaudeCli::new(vec![
        "sh".into(),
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
    // No process has a home folder open (a real `lsof` may be missing on a test machine).
    std::fs::write(fake.join("lsof"), "#!/bin/sh\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(fake.join("lsof"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    ctx.lsof = fake.join("lsof");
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
            BTreeMap::new(),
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
                deps: false,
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
    w.start(false);
    let id = w.move_id();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Uploaded, "{:?}", rec.error);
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
    w.start(false);
    let rec = w.src.settle(&w.move_id()).await;
    assert_eq!(rec.step, MoveStep::Failed);
    assert!(rec.error.unwrap().contains("did not wind down"));
    assert!(!w.src.calls().iter().any(|c| c.starts_with("stop")));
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
            deps: false,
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
    let calls = w.src.calls();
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
        detail.starts_with("the session's old copy here is kept: cleaning up failed 3 times (")
            && detail.contains("the background service is busy")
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
    w.src.ctx.moves.sweep_kept();
    assert!(w.src.ctx.moves.get(&id).unwrap().kept);
    std::fs::remove_dir_all(w.src.cfg.join("jobs").join(&w.job)).unwrap();
    w.src.ctx.moves.sweep_kept();
    let rec = w.src.ctx.moves.get(&id).unwrap();
    assert!(!rec.kept && rec.kept_job.is_none());
    assert_eq!(
        rec.detail.as_deref(),
        Some("the session's old copy here was removed")
    );
    assert_eq!(lock::moving_to(&w.sid), None);
    assert!(!w.src.ctx.moves.progress().iter().any(|p| p.kept));
}

#[tokio::test]
async fn a_worktree_changed_after_the_move_keeps_its_job() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    w.uploaded().await;
    let id = w.move_id();
    write(&w.folder.join("later.txt"), "after the move\n");
    git(&w.folder, &["add", "later.txt"]);
    git(&w.folder, &["commit", "-qm", "after the move"]);
    // Another try would wait longer than the settle below allows.
    let mut ctx = clone_ctx(&w.src.ctx);
    ctx.timing.cleanup_backoff = Duration::from_secs(60);
    let ctx = Arc::new(ctx);
    source::finish(&ctx, &id).unwrap();
    let rec = settle_ctx(&ctx, &id).await;
    assert_eq!(rec.step, MoveStep::Done);
    let detail = rec.detail.unwrap();
    assert!(
        detail.starts_with("the session's old copy here is kept: ")
            && detail.contains("worktree changed after the move")
            && detail.ends_with(&format!(
                "; its old folder has changes since the move: commit or clean them, then \
                 remove it by hand (claude rm {} on laptop)",
                w.job
            )),
        "{detail}"
    );
    assert_eq!(detail.matches("by hand").count(), 1, "{detail}");
    // The report the server reads carries the note.
    let p = w
        .src
        .ctx
        .moves
        .progress()
        .into_iter()
        .find(|p| p.move_id == id)
        .unwrap();
    assert_eq!(p.step, MoveStep::Done);
    assert_eq!(p.detail.as_deref(), Some(detail.as_str()));
    assert!(!w.src.calls().iter().any(|c| c.starts_with("rm")));
    assert!(w.src.cfg.join("jobs").join(&w.job).is_dir());
    assert!(w.folder.join("later.txt").is_file());
    // The moved work is kept all the same.
    assert!(rec.ref_name.unwrap().starts_with("refs/pooltime/moved/"));
    // Nothing another try could change: given up at once, the session kept marked.
    assert!(rec.kept && p.kept);
    assert!(!detail.contains("try 1"), "{detail}");
    assert_eq!(lock::moving_to(&w.sid).as_deref(), Some("mini-1"));
    lock::clear_moving(&w.sid);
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
async fn files_the_target_cannot_get_back_keep_the_worktree_saying_so_once() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    write(&w.folder.join(".pooltime/move"), "-notes/private/\n");
    write(&w.folder.join("notes/private/secret.md"), "mine\n");
    w.uploaded().await;
    let id = w.move_id();
    source::finish(&w.src.ctx, &id).unwrap();
    let rec = w.src.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Done);
    let detail = rec.detail.unwrap();
    assert_eq!(
        detail,
        format!(
            "the session's old copy here is kept: the session's worktree holds files the move \
             did not carry (1: secrets, notes in build output, or what .pooltime/move \
             leaves); keep what you need of them, then remove it by hand (claude rm {} on laptop)",
            w.job
        )
    );
    assert!(rec.kept);
    assert!(w.folder.join("notes/private/secret.md").is_file());
    // Nothing is copied aside any more.
    assert!(!w.src.ctx.file(&id, "left").exists());
    lock::clear_moving(&w.sid);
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
    assert_eq!(rec.step, MoveStep::Done);
    assert!(rec.kept);
    assert!(rec
        .detail
        .as_deref()
        .is_some_and(|d| d.contains("the session's worktree holds files the move did not carry")));
    assert!(w.folder.join("target/notes.md").is_file());
    assert!(!w.src.calls().iter().any(|c| *c == format!("rm {}", w.job)));
    lock::clear_moving(&w.sid);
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
    assert_eq!(rec.step, MoveStep::Done, "{:?}", rec.error);
    assert!(rec.kept);
    assert_eq!(
        rec.detail.unwrap(),
        format!(
            "the session's old copy here is kept: an older pooltime made the move, so what it \
             left in the session's worktree is not known; keep what you need of it, then \
             remove it by hand (claude rm {} on laptop)",
            w.job
        )
    );
    assert!(w.folder.join("notes/plan.md").is_file());
    assert!(!w.src.calls().iter().any(|c| *c == format!("rm {}", w.job)));
    lock::clear_moving(&w.sid);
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
    assert_eq!(rec.step, MoveStep::Done);
    assert!(
        rec.detail
            .as_deref()
            .is_some_and(|d| d.contains("the session's worktree holds another checkout (1)")),
        "{:?}",
        rec.detail
    );
    assert!(rec.kept);
    assert!(!w.src.calls().iter().any(|c| c.starts_with("rm")));
    assert!(inner.join("wip.txt").is_file());
    lock::clear_moving(&w.sid);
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
        err.contains("a reply to the session is still restarting it; try again"),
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

/// The case the owner hit: a session in a main checkout using a state folder in home (with a
/// private key a tool reads), three keys of a shared env file, its project memory and the
/// profile's rules. All of it goes; the key and the env keys come from Deploy, never the pack.
#[tokio::test]
async fn a_move_carries_what_the_session_uses_outside_its_checkout() {
    use crate::secrets::{Entries, Keys, Secret};
    let mut w = World::new(false, false, Duration::from_secs(20)).await;
    let home = w.root.join("home");
    let st = home.join(".app-state");
    write(&st.join("results/r1.json"), "{\"ok\":true}");
    write(&st.join("tools/run.sh"), "#!/usr/bin/env python3\n");
    write(&st.join("signing"), "K".repeat(64).as_str());
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(st.join("signing"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    write(
        &home.join(".infra.env"),
        "export A_TOKEN=VALUE-A-FAKE\nexport B_TOKEN=VALUE-B-FAKE\nexport C_TOKEN=VALUE-C-FAKE\nexport UNRELATED=VALUE-U-FAKE\n",
    );
    let main = w.repo.canonicalize().unwrap();
    write(
        &crate::fleet::agent::sync::memory_dir(&w.src.cfg, &main).join("MEMORY.md"),
        "- the deploy needs the signing key\n",
    );
    write(&w.src.cfg.join("rules/house.md"), "a rule\n");
    w.append(&[json!({"type": "assistant", "uuid": "a9", "cwd": w.folder, "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "source ~/.infra.env && cd ~/.app-state && ./tools/run.sh \"$A_TOKEN\" \"$B_TOKEN\" \"$C_TOKEN\""}},
        {"type": "tool_use", "id": "t10", "name": "Read", "input": {"file_path": st.join("results/r1.json")}}
    ]}})]);

    // Two targets with their own home folders: one whose Deploy lacks a key, one with all.
    let deploy = |with_c: bool| -> DeployRead {
        Arc::new(move || {
            let mut keys = BTreeMap::from([
                ("A_TOKEN".to_owned(), Secret::new("VALUE-A-FAKE")),
                ("B_TOKEN".to_owned(), Secret::new("VALUE-B-FAKE")),
            ]);
            if with_c {
                keys.insert("C_TOKEN".to_owned(), Secret::new("VALUE-C-FAKE"));
            }
            use base64::Engine as _;
            Ok(Entries {
                keys: Keys::from(keys),
                files: BTreeMap::from([(
                    "file:~/.app-state/signing".to_owned(),
                    Secret::new(base64::engine::general_purpose::STANDARD.encode("K".repeat(64))),
                )]),
            })
        })
    };
    let home2 = w.root.join("home2");
    let transcript = w.transcript();
    let repos = BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]);
    let lacking = machine_in(
        &w.root,
        "mini-2",
        &w.link,
        &transcript,
        &w.tgt_repo,
        repos.clone(),
        Duration::from_secs(20),
        &w.root.join("home3"),
        Some(deploy(false)),
    );
    w.tgt = machine_in(
        &w.root,
        "mini-1",
        &w.link,
        &transcript,
        &w.tgt_repo,
        repos,
        Duration::from_secs(20),
        &home2,
        Some(deploy(true)),
    );
    std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();

    source::start(
        &w.src.ctx,
        "default",
        StartCmd {
            move_id: w.move_id(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: true,
            deps: true,
            rsync: false,
            tree: true,
            git: w.git_plan(),
        },
    )
    .unwrap();
    let id = w.move_id();
    let up = w.src.settle(&id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    let said = up.detail.clone().unwrap_or_default();
    assert!(
        said.contains("carrying ~/.app-state/")
            && said.contains("project memory, rules, 4 secrets from Deploy"),
        "{said}"
    );
    // The pack holds the folder, memory and rules, and no secret.
    let pack = up.pack.clone().unwrap();
    let bytes = w.store.lock().unwrap().uploads[&pack.upload_id].bytes();
    let pf = w.root.join("pack-check.zst");
    std::fs::write(&pf, bytes).unwrap();
    let into = w.root.join("pack-check");
    let m = pack::read(&pf, &into).unwrap();
    assert!(into.join("home/.app-state/results/r1.json").is_file());
    assert!(into.join("memory/0/MEMORY.md").is_file());
    assert!(into.join("rules/house.md").is_file());
    assert!(!into.join("home/.app-state/signing").exists());
    assert!(!into.join("home/.infra.env").exists());
    let manifest = std::fs::read_to_string(into.join("manifest.json")).unwrap();
    assert!(!manifest.contains("VALUE-"), "no value in the manifest");
    assert_eq!(
        m.extra.deps.as_ref().unwrap().secret_files,
        [PathBuf::from(".app-state/signing")]
    );

    // Deploy lacks C_TOKEN: that target stops before anything is made, naming it.
    target::unpack(&lacking.ctx, w.unpack_cmd(pack.clone())).unwrap();
    let failed = lacking.settle(&id).await;
    assert_eq!(failed.step, MoveStep::Failed);
    let err = failed.error.unwrap();
    assert!(
        err.contains("pooltime secrets add Deploy --env '~/.infra.env:C_TOKEN'"),
        "{err}"
    );
    assert!(!err.contains("VALUE-") && !err.contains("A_TOKEN"), "{err}");
    assert!(!w.root.join("home3/.app-state").exists());

    // The other one has it all.
    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert_eq!(
        std::fs::read_to_string(home2.join(".app-state/results/r1.json")).unwrap(),
        "{\"ok\":true}"
    );
    let key = home2.join(".app-state/signing");
    assert_eq!(std::fs::read_to_string(&key).unwrap(), "K".repeat(64));
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let env = std::fs::read_to_string(home2.join(".infra.env")).unwrap();
    for k in [
        "A_TOKEN=VALUE-A-FAKE",
        "B_TOKEN=VALUE-B-FAKE",
        "C_TOKEN=VALUE-C-FAKE",
    ] {
        assert!(env.contains(k), "{env}");
    }
    assert!(!env.contains("UNRELATED"), "only the keys it uses: {env}");
    // Memory under the target's own path for the repo.
    let tmain = w.tgt_repo.canonicalize().unwrap();
    let mem = crate::fleet::agent::sync::memory_dir(&w.tgt.cfg, &tmain).join("MEMORY.md");
    assert!(mem.is_file(), "{}", mem.display());
    assert!(w.tgt.cfg.join("rules/house.md").is_file());

    // The note says what came and from where, never a value.
    target::go(&w.tgt.ctx, &id).unwrap();
    let done = w.tgt.settle(&id).await;
    assert_eq!(done.step, MoveStep::Running, "{:?}", done.error);
    let calls = w.tgt.calls();
    let line = &calls[index_of(&calls, &format!("--bg --resume {}", w.sid))];
    assert!(
        line.contains("These came with you from laptop, at the same paths: `~/.app-state/`"),
        "{line}"
    );
    assert!(
        line.contains("Restored from Bitwarden's Deploy collection"),
        "{line}"
    );
    assert!(
        line.contains("A_TOKEN, B_TOKEN, C_TOKEN in `~/.infra.env`"),
        "{line}"
    );
    assert!(!line.contains("VALUE-"), "{line}");
    lock::clear_moving(&w.sid);
}

/// An abort after the target got the session ready takes its restored files back out.
#[tokio::test]
async fn an_abort_undoes_restored_dependencies() {
    use crate::secrets::{Entries, Secret};
    let mut w = World::new(false, false, Duration::from_secs(20)).await;
    let st = w.root.join("home/.app-state");
    write(&st.join("results/r1.json"), "{}");
    write(&st.join("signing"), "FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(st.join("signing"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    w.append(&[json!({"type": "assistant", "uuid": "a9", "cwd": w.folder, "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "ls ~/.app-state/results"}}
    ]}})]);
    let home2 = w.root.join("home2");
    let deploy: DeployRead = Arc::new(|| {
        use base64::Engine as _;
        Ok(Entries {
            keys: Default::default(),
            files: BTreeMap::from([(
                "file:~/.app-state/signing".to_owned(),
                Secret::new(
                    base64::engine::general_purpose::STANDARD
                        .encode("FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000"),
                ),
            )]),
        })
    });
    let transcript = w.transcript();
    w.tgt = machine_in(
        &w.root,
        "mini-1",
        &w.link,
        &transcript,
        &w.tgt_repo,
        BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
        Duration::from_secs(20),
        &home2,
        Some(deploy),
    );
    std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
    source::start(
        &w.src.ctx,
        "default",
        StartCmd {
            move_id: w.move_id(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: true,
            deps: true,
            rsync: false,
            tree: true,
            git: w.git_plan(),
        },
    )
    .unwrap();
    let id = w.move_id();
    let up = w.src.settle(&id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    let pack = up.pack.unwrap();
    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack.clone())).unwrap();
    let mut rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert!(home2.join(".app-state/signing").is_file());
    assert!(home2.join(".app-state/results/r1.json").is_file());
    // Cut off by a restart while it put them back (its record says nothing was written): the
    // journal undoes the first try, and the second puts all of it back, the key too.
    rec.step = MoveStep::Unpacking;
    rec.deps_written = None;
    w.tgt.ctx.save(&mut rec).unwrap();
    target::unpack(&w.tgt.ctx, w.unpack_cmd(pack)).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert_eq!(
        std::fs::read_to_string(home2.join(".app-state/signing")).unwrap(),
        "FAKEKEYFAKEKEYFAKEKEYFAKEKEY0000"
    );
    assert!(home2.join(".app-state/results/r1.json").is_file());
    target::abort(&w.tgt.ctx, &id).unwrap();
    let gone = w.tgt.settle(&id).await;
    assert_eq!(gone.step, MoveStep::Aborted, "{:?}", gone.error);
    assert!(!home2.join(".app-state/signing").exists());
    assert!(!home2.join(".app-state/results/r1.json").exists());
    assert!(
        !home2.join(".app-state").exists(),
        "the folders the move made go too"
    );
    lock::clear_moving(&w.sid);
}

/// A move that carried a home folder: the source's copy is untouched until the target runs
/// the session; then, used by no other session here, it is renamed with a marker saying where
/// it went, and the note says so. Used by another session, it only gets the marker. A move
/// given up never touches it.
#[tokio::test]
async fn the_source_renames_or_marks_a_carried_home_folder_once_the_target_has_it() {
    for (other_uses_it, abort) in [(false, false), (true, false), (false, true)] {
        let mut w = World::new(false, false, Duration::from_secs(20)).await;
        let st = w.root.join("home/.example-state");
        write(&st.join("ledger.json"), "{\"last\":1}");
        w.append(&[json!({"type": "assistant", "uuid": "a9", "cwd": w.folder, "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "cat ~/.example-state/ledger.json"}}
        ]}})]);
        if other_uses_it {
            // Another session in the same profile, stopped, that used the folder too.
            let other = "e81e0000-1111-4222-8333-444455556666";
            write(
                &w.src
                    .cfg
                    .join("projects/-elsewhere")
                    .join(format!("{other}.jsonl")),
                &format!(
                    "{}\n",
                    json!({"type": "assistant", "cwd": "/tmp", "message": {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": st.join("ledger.json")}}
                    ]}})
                ),
            );
            let mut rows: serde_json::Value = serde_json::from_slice(
                &std::fs::read(w.src.fake.join("agents-stopped.json")).unwrap(),
            )
            .unwrap();
            rows.as_array_mut().unwrap().push(json!({"id": "e81e0000", "sessionId": other, "name": "other", "cwd": "/tmp", "kind": "background", "state": "done"}));
            std::fs::write(w.src.fake.join("agents-stopped.json"), rows.to_string()).unwrap();
        }
        let home2 = w.root.join("home2");
        let transcript = w.transcript();
        w.tgt = machine_in(
            &w.root,
            "mini-1",
            &w.link,
            &transcript,
            &w.tgt_repo,
            BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
            Duration::from_secs(20),
            &home2,
            None,
        );
        std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
        source::start(
            &w.src.ctx,
            "default",
            StartCmd {
                move_id: w.move_id(),
                session_id: w.sid.clone(),
                to: "mini-1".into(),
                force: true,
                deps: true,
                rsync: false,
                tree: true,
                git: w.git_plan(),
            },
        )
        .unwrap();
        let id = w.move_id();
        let up = w.src.settle(&id).await;
        assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
        let homes = w.src.ctx.file(&id, stale::HOMES);
        assert!(homes.is_file());
        // Not before the target has it.
        assert!(st.join("ledger.json").is_file() && !st.join(stale::MARKER).exists());
        if abort {
            source::abort(&w.src.ctx, &id, None).unwrap();
            let gone = w.src.settle(&id).await;
            assert_eq!(gone.step, MoveStep::Aborted, "{:?}", gone.error);
            assert!(st.join("ledger.json").is_file() && !st.join(stale::MARKER).exists());
            assert!(!homes.exists());
            lock::clear_moving(&w.sid);
            continue;
        }
        target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
        assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Prepared);
        target::go(&w.tgt.ctx, &id).unwrap();
        assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Running);
        assert!(home2.join(".example-state/ledger.json").is_file());

        source::finish(&w.src.ctx, &id).unwrap();
        let done = w.src.settle(&id).await;
        assert_eq!(done.step, MoveStep::Done, "{:?}", done.error);
        let note = done.detail.clone().unwrap_or_default();
        let home = w.root.join("home");
        let moved: Vec<PathBuf> = std::fs::read_dir(&home)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().contains(".example-state.moved-"))
            .collect();
        let marked_at = if other_uses_it {
            assert!(moved.is_empty(), "{moved:?}");
            assert!(
                note.contains("~/.example-state/ stays here, marked as moved to mini-1 (a session or a process here uses it)"),
                "{note}"
            );
            st.clone()
        } else {
            assert_eq!(moved.len(), 1, "{moved:?}");
            assert!(!st.exists());
            assert!(
                note.contains("~/.example-state/ was renamed ~/.example-state.moved-")
                    && note.contains("on mini-1"),
                "{note}"
            );
            moved[0].clone()
        };
        assert!(marked_at.join("ledger.json").is_file());
        let marker: stale::Marker =
            serde_json::from_slice(&std::fs::read(marked_at.join(stale::MARKER)).unwrap()).unwrap();
        assert_eq!(
            (marker.to.as_str(), marker.move_id.as_str()),
            ("mini-1", id.as_str())
        );
        assert_eq!(marker.renamed, !other_uses_it);
        assert!(!homes.exists());
        assert!(!note.contains(&w.root.display().to_string()), "{note}");
        // Finishing again does nothing more and says the same.
        source::finish(&w.src.ctx, &id).unwrap();
        assert_eq!(w.src.settle(&id).await.detail.unwrap_or_default(), note);
        lock::clear_moving(&w.sid);
    }
}

/// The session coming back to the source before its home folders are settled leaves them as
/// they are: by a newer move that resumed it here, or by running here again.
#[tokio::test]
async fn a_session_back_on_the_source_keeps_its_home_folders() {
    for by_move in [true, false] {
        let mut w = World::new(false, false, Duration::from_secs(20)).await;
        let st = w.root.join("home/.example-state");
        write(&st.join("ledger.json"), "{\"last\":1}");
        w.append(&[json!({"type": "assistant", "uuid": "a9", "cwd": w.folder, "message": {"role": "assistant", "content": [
            {"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "cat ~/.example-state/ledger.json"}}
        ]}})]);
        let home2 = w.root.join("home2");
        let transcript = w.transcript();
        w.tgt = machine_in(
            &w.root,
            "mini-1",
            &w.link,
            &transcript,
            &w.tgt_repo,
            BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
            Duration::from_secs(20),
            &home2,
            None,
        );
        std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
        source::start(
            &w.src.ctx,
            "default",
            StartCmd {
                move_id: w.move_id(),
                session_id: w.sid.clone(),
                to: "mini-1".into(),
                force: true,
                deps: true,
                rsync: false,
                tree: true,
                git: w.git_plan(),
            },
        )
        .unwrap();
        let id = w.move_id();
        let up = w.src.settle(&id).await;
        assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
        target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
        assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Prepared);
        target::go(&w.tgt.ctx, &id).unwrap();
        assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Running);

        let mut rec = w.src.rec(&id);
        let homes = w.src.ctx.file(&id, stale::HOMES);
        assert!(homes.is_file());
        let note = if by_move {
            // A newer move brought it back here and resumed it.
            let mut back = rec.clone();
            back.id = "m00000000000000ff".into();
            back.side = MoveSide::Target;
            back.step = MoveStep::Running;
            back.created_at = rec.created_at + Duration::from_secs(1);
            w.src.ctx.moves.put(&back).unwrap();
            let note = stale::after_move(&w.src.ctx, &mut rec).await;
            assert_eq!(note, None);
            assert!(!st.join(stale::MARKER).exists());
            assert!(!homes.exists());
            note
        } else {
            // It runs here again (its row is live): it counts as using its folders.
            std::fs::remove_file(w.src.fake.join("stopped")).unwrap();
            let note = stale::after_move(&w.src.ctx, &mut rec).await;
            assert!(st.join(stale::MARKER).is_file());
            note
        };
        assert!(st.join("ledger.json").is_file(), "{note:?}");
        if !by_move {
            let n = note.unwrap_or_default();
            assert!(n.contains("stays here, marked as moved to mini-1"), "{n}");
        }
        lock::clear_moving(&w.sid);
    }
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
    use std::os::unix::fs::PermissionsExt;
    let bin = w.root.join("fake-bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [("ssh", ssh_script), ("pooltime", FAKE_POOLTIME)] {
        std::fs::write(bin.join(name), body).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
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

/// Start the move from `src` asking for rsync (`deps` too when asked).
fn start_rsync(w: &World, src: &Arc<MoveCtx>, deps: bool) {
    source::start(
        src,
        "default",
        StartCmd {
            move_id: w.move_id(),
            session_id: w.sid.clone(),
            to: "mini-1".into(),
            force: true,
            deps,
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
    start_rsync(&w, &src, false);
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

#[tokio::test]
async fn a_failed_rsync_sends_the_whole_pack_instead() {
    let w = World::new(true, false, Duration::from_secs(20)).await;
    let refused = "#!/bin/sh\necho \"pooltime ssh: mini-1: mini-1 takes shells only from the \
                   machines in its [shell] allow_from\" >&2\nexit 255\n";
    let src = shipping(&w.src, Some(local_ship(&w, &w.tgt, refused)));
    start_rsync(&w, &src, false);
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
    write(&inbox.join("home/.app-state/partial.json"), "{");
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
    start_rsync(&w, &src, false);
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

/// With rsync, what the session uses outside its checkout goes too (a home folder, memory and
/// rules), its key still only from Deploy, never copied.
#[tokio::test]
async fn rsync_carries_home_folders_but_never_a_secret() {
    use crate::secrets::{Entries, Keys, Secret};
    if !have_rsync() {
        eprintln!("rsync is not installed: skipped");
        return;
    }
    let mut w = World::new(false, false, Duration::from_secs(20)).await;
    let home = w.root.join("home");
    let st = home.join(".app-state");
    write(&st.join("results/r1.json"), "{\"ok\":true}");
    write(&st.join("signing"), "K".repeat(64).as_str());
    // The app's own state, private by its mode only: a ledger, a cached page, a script that
    // reads its password from the environment. All of it goes, still private.
    let state = [
        ("ledger/2026-11.json", "{\"entries\":[{\"id\":1}]}"),
        ("cache/pages/p1.json", "{\"html\":\"<p>hi</p>\"}"),
        (
            "bin/sync.sh",
            "#!/bin/sh\ncurl -u \"me:$APP_PASSWORD\" https://example.com/\n",
        ),
    ];
    {
        use std::os::unix::fs::PermissionsExt;
        for (rel, body) in std::iter::once(("signing", "")).chain(state) {
            if !body.is_empty() {
                write(&st.join(rel), body);
            }
            std::fs::set_permissions(st.join(rel), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    let main = w.repo.canonicalize().unwrap();
    write(
        &crate::fleet::agent::sync::memory_dir(&w.src.cfg, &main).join("MEMORY.md"),
        "- the deploy needs the signing key\n",
    );
    write(&w.src.cfg.join("rules/house.md"), "a rule\n");
    w.append(&[json!({"type": "assistant", "uuid": "a9", "cwd": w.folder, "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "t10", "name": "Read", "input": {"file_path": st.join("results/r1.json")}}
    ]}})]);
    let deploy: DeployRead = Arc::new(|| {
        use base64::Engine as _;
        Ok(Entries {
            keys: Keys::from(BTreeMap::new()),
            files: BTreeMap::from([(
                "file:~/.app-state/signing".to_owned(),
                Secret::new(base64::engine::general_purpose::STANDARD.encode("K".repeat(64))),
            )]),
        })
    });
    let home2 = w.root.join("home2");
    w.tgt = machine_in(
        &w.root,
        "mini-1",
        &w.link,
        &w.transcript(),
        &w.tgt_repo,
        BTreeMap::from([("app".to_owned(), w.tgt_repo.display().to_string())]),
        Duration::from_secs(20),
        &home2,
        Some(deploy),
    );
    std::fs::write(w.tgt.fake.join("agents.json"), "[]").unwrap();
    let src = shipping(&w.src, Some(local_ship(&w, &w.tgt, FAKE_SSH)));
    start_rsync(&w, &src, true);
    let id = w.move_id();
    let up = settle_ctx(&src, &id).await;
    assert_eq!(up.step, MoveStep::Uploaded, "{:?}", up.error);
    assert!(up.rsync_done, "{:?}", up.rsync_skipped);
    let said = up.detail.clone().unwrap_or_default();
    assert!(said.contains("carrying ~/.app-state/"), "{said}");
    let inbox = w.tgt.ctx.file(&id, "in");
    assert!(inbox.join("home/.app-state/results/r1.json").is_file());
    assert!(inbox.join("memory/0/MEMORY.md").is_file());
    assert!(inbox.join("rules/house.md").is_file());
    assert!(
        !inbox.join("home/.app-state/signing").exists(),
        "a key never travels"
    );
    target::unpack(&w.tgt.ctx, w.unpack_cmd(up.pack.clone().unwrap())).unwrap();
    let rec = w.tgt.settle(&id).await;
    assert_eq!(rec.step, MoveStep::Prepared, "{:?}", rec.error);
    assert!(home2.join(".app-state/results/r1.json").is_file());
    for (rel, body) in state {
        use std::os::unix::fs::PermissionsExt;
        let at = home2.join(".app-state").join(rel);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(std::fs::read_to_string(&at).unwrap(), body, "{rel}");
        assert_eq!(mode(&at), 0o600, "{rel}");
    }
    assert!(home2.join(".app-state/signing").is_file(), "from Deploy");
    // An abort undoes it all, as with a pack.
    target::abort(&w.tgt.ctx, &id).unwrap();
    assert_eq!(w.tgt.settle(&id).await.step, MoveStep::Aborted);
    assert!(!home2.join(".app-state").exists());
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
    start_rsync(&w, &src, false);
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
                deps: false,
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
    super::pack::write_files(&m, None, &w.root, &[], &[], &[], &out).unwrap();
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
            home: &w.root.join("home"),
            deploy: None,
            profiles: &[],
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
    assert!(done.kept);
    assert!(
        done.detail
            .as_deref()
            .is_some_and(|d| d
                .contains("the session's worktree holds files the move did not carry (1: secrets")),
        "{:?}",
        done.detail
    );
    assert!(w.folder.join(".env").is_file());
    assert!(w.folder.join("config/release.properties").is_file());
    assert!(!w.src.ctx.file(&id, "left").exists());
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
    use std::os::unix::fs::PermissionsExt;
    let bin = w.root.join(format!("git-bin-{other}"));
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [("ssh", gitssh::tests::FAKE_SSH), ("pooltime", pooltime)] {
        std::fs::write(bin.join(name), body).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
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
    n.lsof = c.lsof.clone();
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
            deps: false,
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
            deps: false,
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
    use std::os::unix::fs::PermissionsExt;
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
        std::fs::write(hooks.join(name), body).unwrap();
        std::fs::set_permissions(hooks.join(name), std::fs::Permissions::from_mode(0o755))
            .unwrap();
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
