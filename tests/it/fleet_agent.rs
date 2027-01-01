//! The fleet agent against the real fleet server (own runtime, real TLS on loopback) and a fake
//! `claude` shell script.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pooltime::fleet::agent::{self, AgentConfig};
use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::proto::{Snapshot, PROTOCOL_VERSION, VERSION_HEADER};
use pooltime::fleet::server::auth::{CodeTrust, FleetAuth, Role, JOIN_TTL};
use pooltime::fleet::server::{self, FleetState, Settings};
use pooltime::fleet::tls;
use serde_json::{json, Value};

use crate::support::{eventually, procs};

pub(crate) struct Server {
    dir: Arc<tempfile::TempDir>,
    port: u16,
    pub(crate) base: String,
    fingerprint: String,
    pub(crate) state: Arc<FleetState>,
    settings: Settings,
    rt: Option<tokio::runtime::Runtime>,
}

impl Server {
    fn start(dir: Arc<tempfile::TempDir>, port: u16) -> Server {
        let settings = Settings {
            uploads: Some(server::uploads::UploadSettings::under(
                dir.path().join("uploads"),
            )),
            ..Settings::default()
        };
        Server::start_with(dir, port, settings)
    }

    /// A server with `settings`, its state (certificate, machines, uploads) in `dir`, ticking
    /// its moves as the daemon does.
    pub(crate) fn start_with(dir: Arc<tempfile::TempDir>, port: u16, settings: Settings) -> Server {
        let material = tls::load_or_create(&dir.path().join("tls"), None).unwrap();
        let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
        let state = FleetState::new(auth, settings.clone());
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let listener = {
            let _guard = rt.enter();
            let std_l = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            std_l.set_nonblocking(true).unwrap();
            tokio::net::TcpListener::from_std(std_l).unwrap()
        };
        let port = listener.local_addr().unwrap().port();
        let router = server::router(state.clone());
        let cfg = tls::server_config(&material).unwrap();
        {
            let _guard = rt.enter();
            state.start_move_ticks();
        }
        rt.spawn(async move {
            let _ = server::serve(listener, cfg, router).await;
        });
        Server {
            dir,
            port,
            base: format!("https://127.0.0.1:{port}"),
            fingerprint: material.fingerprint,
            state,
            settings,
            rt: Some(rt),
        }
    }

    pub(crate) fn new() -> Server {
        Server::start(Arc::new(tempfile::tempdir().unwrap()), 0)
    }

    /// Stop the server (dropping every connection) and start it again on the same port, state
    /// directory and certificate.
    pub(crate) fn restart(mut self) -> Server {
        self.rt.take().unwrap().shutdown_background();
        let port = self.port;
        let dir = self.dir.clone();
        std::thread::sleep(Duration::from_millis(200));
        Server::start_with(dir, port, self.settings.clone())
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub(crate) fn code(&self, role: Role, name: &str) -> String {
        self.state
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                &self.base,
                CodeTrust::Pinned(&self.fingerprint),
            )
            .unwrap()
    }

    pub(crate) async fn view_token(&self, name: &str) -> String {
        let jc =
            pooltime::fleet::server::auth::JoinCode::decode(&self.code(Role::View, name)).unwrap();
        let client = tls::pinned_client(
            &tls::join_trust(&self.base, &self.fingerprint)
                .await
                .unwrap(),
        )
        .unwrap();
        let v: Value = client
            .post(format!("{}/fleet/v1/join", self.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .json(&json!({"code": jc.code}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["token"].as_str().unwrap().to_string()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

pub(crate) struct View {
    client: reqwest::Client,
    pub(crate) base: String,
    pub(crate) token: String,
}

impl View {
    pub(crate) async fn new(s: &Server) -> View {
        let pem = tls::join_trust(&s.base, &s.fingerprint).await.unwrap();
        View {
            client: tls::pinned_client(&pem).unwrap(),
            base: s.base.clone(),
            token: s.view_token("laptop").await,
        }
    }

    pub(crate) fn req(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        self.req_as(&self.token, method, path)
    }

    /// A request of another caller's, such as a machine.
    pub(crate) fn req_as(&self, token: &str, method: &str, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method.parse().unwrap(), format!("{}{path}", self.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(token)
    }

    pub(crate) async fn snapshot(&self) -> Option<Snapshot> {
        self.req("GET", "/fleet/v1/sessions")
            .send()
            .await
            .ok()?
            .json()
            .await
            .ok()
    }

    pub(crate) async fn post(&self, path: &str, body: Value) -> Value {
        self.req("POST", path)
            .json(&body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

/// A fake `claude`: logs `cwd|args`, lists `agents.json`, and:
/// - `--version`: `version` when there is one, else 2.1.99;
/// - `--bg` (a dispatch): lists `agents-after.json` (and writes the new job's state when
///   `write-state` exists); `--bg --resume <sid> --name=<n>`: after `resume-delay` seconds when
///   that file exists, writes the job's (the id's first eight characters) `state.json` with
///   this folder, lists it running, and has it read its message: the first line goes into its
///   conversation, where it has one (at the end of this second: `date` may know no smaller part);
/// - `stop` / `respawn` / `rm`: list `agents-stopped.json` / `agents-idle.json` /
///   `agents-removed.json` when there is one; `respawn` also appends `answer` to the transcript
///   named in `transcript`, and `rm` removes the job's folder.
const FAKE_CLAUDE: &str = r#"echo "$PWD|$*" >> "$FAKE_DIR/calls.log"
list() { if [ -f "$FAKE_DIR/$1" ]; then cp "$FAKE_DIR/$1" "$FAKE_DIR/agents.json"; fi; }
case "$1" in
  --version) if [ -f "$FAKE_DIR/version" ]; then cat "$FAKE_DIR/version"; else echo "2.1.99 (Claude Code)"; fi ;;
  agents) cat "$FAKE_DIR/agents.json" ;;
  --bg)
    if [ "$2" = "--resume" ]; then
      if [ -f "$FAKE_DIR/resume-delay" ]; then sleep "$(cat "$FAKE_DIR/resume-delay")"; fi
      job=$(echo "$3" | cut -c1-8)
      name="${4#--name=}"
      mkdir -p "$FAKE_DIR/config/jobs/$job"
      printf '{"sessionId":"%s","name":"%s","state":"working","cwd":"%s"}' "$3" "$name" "$PWD" > "$FAKE_DIR/config/jobs/$job/state.json"
      printf '[{"id":"%s","sessionId":"%s","name":"%s","cwd":"%s","kind":"background","state":"working","pid":4343,"status":"busy"}]' "$job" "$3" "$name" "$PWD" > "$FAKE_DIR/agents.json"
      for said in "$@"; do :; done
      said=$(printf '%s\n' "$said" | head -n 1 | sed 's/[\\"]/\\&/g')
      for t in "$FAKE_DIR"/config/projects/*/"$3.jsonl"; do
        if [ -f "$t" ]; then
          printf '{"type":"user","uuid":"said","sessionId":"%s","timestamp":"%s","message":{"role":"user","content":"%s"}}\n' "$3" "$(date -u +%Y-%m-%dT%H:%M:%S.999Z)" "$said" >> "$t"
        fi
      done
      printf 'backgrounded · %s · placed\n' "$job"
      exit 0
    fi
    cp "$FAKE_DIR/agents-after.json" "$FAKE_DIR/agents.json"
    if [ -f "$FAKE_DIR/write-state" ]; then
      mkdir -p "$FAKE_DIR/config/jobs/bbbb2222"
      printf '{"sessionId":"bbbb2222-0000-0000-0000-000000000002","name":"new","state":"working","cwd":"%s"}' "$PWD" > "$FAKE_DIR/config/jobs/bbbb2222/state.json"
    fi
    printf 'backgrounded · bbbb2222 · placed\n  claude agents ...\n' ;;
  stop) list agents-stopped.json ;;
  respawn)
    if [ -f "$FAKE_DIR/answer" ]; then cat "$FAKE_DIR/answer" >> "$(cat "$FAKE_DIR/transcript")"; fi
    list agents-idle.json ;;
  rm)
    if [ -n "$2" ]; then rm -rf "$FAKE_DIR/config/jobs/$2"; fi
    list agents-removed.json ;;
esac
true
"#;

const SESSION_A: &str = r#"{"id":"aaaa1111","sessionId":"aaaa1111-0000-0000-0000-000000000001","name":"first","cwd":"/r","kind":"background","state":"working"}"#;
const SESSION_B: &str = r#"{"id":"bbbb2222","sessionId":"bbbb2222-0000-0000-0000-000000000002","name":"new","cwd":"/r","kind":"background","state":"working"}"#;

pub(crate) struct Fake {
    pub(crate) dir: tempfile::TempDir,
}

impl Fake {
    pub(crate) fn new() -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        std::fs::write(p.join("claude.sh"), FAKE_CLAUDE).unwrap();
        std::fs::write(p.join("agents.json"), format!("[{SESSION_A}]")).unwrap();
        std::fs::write(
            p.join("agents-after.json"),
            format!("[{SESSION_A},{SESSION_B}]"),
        )
        .unwrap();
        std::fs::create_dir(p.join("config")).unwrap();
        Fake { dir }
    }

    pub(crate) fn argv(&self) -> Vec<String> {
        vec![
            "sh".into(),
            self.dir.path().join("claude.sh").to_string_lossy().into(),
        ]
    }

    pub(crate) fn cli(&self) -> ClaudeCli {
        let mut cli = ClaudeCli::new(self.argv());
        cli.config_dir = Some(self.dir.path().join("config"));
        cli.env
            .insert("FAKE_DIR".into(), self.dir.path().to_string_lossy().into());
        cli
    }

    pub(crate) fn calls(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("calls.log")).unwrap_or_default()
    }
}

pub(crate) struct Agent {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Agent {
    pub(crate) async fn stop(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("agent exits on shutdown")
            .unwrap();
    }
}

pub(crate) async fn join_and_configure(
    server: &Server,
    name: &str,
    fake: &Fake,
    fleet_dir: &Path,
    repo: &Path,
) -> AgentConfig {
    agent::join(fleet_dir, &server.code(Role::Machine, name))
        .await
        .unwrap();
    let mut cfg = AgentConfig::load(fleet_dir).unwrap();
    assert_eq!(cfg.machine, name);
    cfg.claude = fake.argv();
    cfg.ssh = Some(format!("x@{name}.local"));
    cfg.repos
        .insert("app".into(), repo.to_string_lossy().into());
    // Clones go beside the fleet folder, never into the home folder's `~/git`.
    cfg.clone_root = Some(fleet_dir.join("clones").to_string_lossy().into());
    cfg.save(fleet_dir).unwrap();
    AgentConfig::load(fleet_dir).unwrap()
}

pub(crate) fn spawn_agent(cfg: AgentConfig, fake: &Fake) -> Agent {
    spawn_agent_with(cfg, fake.cli())
}

/// Run the agent for `cfg` with `cli` as its Claude Code, until [`Agent::stop`].
pub(crate) fn spawn_agent_with(cfg: AgentConfig, cli: ClaudeCli) -> Agent {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        agent::run(cfg, cli, async {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });
    Agent {
        stop: Some(tx),
        task,
    }
}

async fn has_session(view: &View, session_id: &str) -> bool {
    view.snapshot()
        .await
        .is_some_and(|s| s.sessions.iter().any(|x| x.info.session_id == session_id))
}

#[tokio::test]
async fn joined_agent_reports_and_serves_dispatch_and_stop() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    assert_eq!(cfg.server, server.base);
    let mode = std::fs::metadata(AgentConfig::path(fleet.path()))
        .unwrap()
        .permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o600
    );

    // Ticks too slow to matter here: only a report sent because of a command shows it.
    let mut cfg = cfg;
    cfg.report_every = Duration::from_secs(30);
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;

    let snap = view.snapshot().await.unwrap();
    let m = &snap.machines[0];
    assert_eq!(m.name, "mini");
    assert!(m.online);
    assert_eq!(m.ssh.as_deref(), Some("x@mini.local"));
    assert_eq!(m.cc_version.as_deref(), Some("2.1.99"));
    // The test process's own CLAUDE_CONFIG_DIR may be pinned in front.
    let cmd = fake.argv().join(" ");
    assert!(
        m.claude_cmd
            .as_deref()
            .is_some_and(|c| c.ends_with(cmd.as_str())),
        "{:?}",
        m.claude_cmd
    );
    assert_eq!(m.repos.len(), 1);
    assert_eq!(m.repos[0].name, "app");
    assert_eq!(
        m.pooltime_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    let res = &m.resources;
    assert!(res.disk_total_bytes.is_some_and(|t| t > 0), "{res:?}");
    assert!(res.disk_free_bytes <= res.disk_total_bytes);
    assert!(res.mem_total_bytes.is_some_and(|t| t > 0), "{res:?}");
    assert!(res.worktrees.is_empty(), "the repo is not a git checkout");
    for c in ["dispatch", "stop", "remove"] {
        assert!(m.capabilities.iter().any(|x| x == c));
    }

    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "task one", "prompt": "do it"}),
        )
        .await;
    assert_eq!(out["machine"], "mini");
    assert_eq!(out["result"]["ok"], true, "{out}");
    assert_eq!(
        out["result"]["session_id"],
        "bbbb2222-0000-0000-0000-000000000002"
    );
    let want_cwd: PathBuf = repo.path().canonicalize().unwrap();
    assert!(
        fake.calls().lines().any(|l| {
            let (cwd, args) = l.split_once('|').unwrap();
            args.starts_with("--bg --name=task one ")
                && args.ends_with(" -- do it")
                && Path::new(cwd).canonicalize().unwrap() == want_cwd
        }),
        "calls: {}",
        fake.calls()
    );

    // The agent reports right after the dispatch, not on its next tick, so a view opening the
    // new session isn't kept waiting.
    let reported = async {
        while !has_session(&view, "bbbb2222-0000-0000-0000-000000000002").await {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(3), reported)
        .await
        .expect("the new session is reported at once");
    let out = view
        .post(
            "/fleet/v1/sessions/bbbb2222-0000-0000-0000-000000000002/stop",
            json!({}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    assert!(fake.calls().lines().any(|l| l.ends_with("|stop bbbb2222")));

    let out = view
        .post(
            "/fleet/v1/sessions/aaaa1111-0000-0000-0000-000000000001/remove",
            json!({}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    assert!(fake.calls().lines().any(|l| l.ends_with("|rm aaaa1111")));

    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "x", "prompt": "y", "machine": "mini"}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true);
    // Acked delivery: each command ran once, though the agent polls again right after each.
    for call in ["|stop bbbb2222", "|rm aaaa1111"] {
        assert_eq!(
            fake.calls().lines().filter(|l| l.ends_with(call)).count(),
            1,
            "{call}"
        );
    }
    agent.stop().await;
}

#[tokio::test]
async fn a_pasted_image_reaches_the_session_as_a_file() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;
    let snap = view.snapshot().await.unwrap();
    assert!(snap.machines[0].capabilities.iter().any(|c| c == "images"));

    let png = b"\x89PNG fake image bytes";
    let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png);
    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "look", "prompt": "[Image #1] what is this?",
                   "images": [{"id": 1, "ext": "png", "data": data}]}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    let call = fake
        .calls()
        .lines()
        .find(|l| l.contains("--bg --name=look"))
        .map(str::to_owned)
        .expect("claude --bg ran");
    let path = call
        .split("[Image: source: ")
        .nth(1)
        .and_then(|r| r.split(']').next())
        .expect("the prompt points at the image");
    assert!(
        call.contains("[Image #1] what is this? [Image: source: "),
        "{call}"
    );
    assert_eq!(std::fs::read(path).unwrap(), png);
    let _ = std::fs::remove_file(path);
    agent.stop().await;
}

#[tokio::test]
async fn an_uploaded_file_lands_in_the_sessions_folder_intact() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    // The session runs in the repo's folder.
    let cwd = repo.path().canonicalize().unwrap();
    let session = SESSION_A.replace(r#""cwd":"/r""#, &format!(r#""cwd":{}"#, json!(cwd)));
    std::fs::write(fake.dir.path().join("agents.json"), format!("[{session}]")).unwrap();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    let sid = "aaaa1111-0000-0000-0000-000000000001";
    eventually("agent report", || async { has_session(&view, sid).await }).await;
    let snap = view.snapshot().await.unwrap();
    assert!(snap.server_capabilities.iter().any(|c| c == "uploads"));
    assert!(snap.machines[0].capabilities.iter().any(|c| c == "uploads"));

    // A few MiB, in chunks.
    let file: Vec<u8> = (0..(9usize << 20) + 123)
        .map(|i| (i * 7 % 253) as u8)
        .collect();
    let sha = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&file));
    let st = view
        .post(
            &format!("/fleet/v1/sessions/{sid}/uploads"),
            json!({"name": "../clip.mp4", "size": file.len(), "sha256": sha, "mime": "video/mp4"}),
        )
        .await;
    let id = st["upload_id"].as_str().expect("an upload id").to_owned();
    let chunk = st["chunk_size"].as_u64().unwrap() as usize;
    assert_eq!(st["chunks"], 3);
    for (i, c) in file.chunks(chunk).enumerate() {
        let r = view
            .req("PUT", &format!("/fleet/v1/uploads/{id}/chunks/{i}"))
            .header("content-type", "application/octet-stream")
            .body(c.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 204, "chunk {i}");
    }
    let out = loop {
        let r = view
            .req("POST", &format!("/fleet/v1/uploads/{id}/finish"))
            .send()
            .await
            .unwrap();
        let code = r.status().as_u16();
        let out: Value = r.json().await.unwrap();
        match code {
            200 => break out,
            202 => continue,
            _ => panic!("{code} {out}"),
        }
    };
    assert_eq!(out["path"], ".pooltime-uploads/clip.mp4", "{out}");
    let landed = repo.path().join(".pooltime-uploads/clip.mp4");
    assert!(std::fs::read(&landed).unwrap() == file, "the bytes differ");
    // Nothing else there (the temporary file went), and the server let go of it.
    let names: Vec<_> = std::fs::read_dir(landed.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert_eq!(server.state.uploads.as_ref().unwrap().held(), 0);
    agent.stop().await;
}

#[tokio::test]
async fn a_change_to_a_sessions_files_is_reported_at_once() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let job = fake.dir.path().join("config/jobs/aaaa1111");
    std::fs::create_dir_all(&job).unwrap();
    let mut cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    // Ticks too slow to matter: only the watch on the session files can show the change.
    cfg.report_every = Duration::from_secs(30);
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;
    // Past the start-up reports (a first command poll asks for one more), so only the watch
    // can show what follows.
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Claude Code renames the session: its listing and its state.json change.
    std::fs::write(
        fake.dir.path().join("agents.json"),
        format!(
            "[{}]",
            SESSION_A.replace(r#""name":"first""#, r#""name":"renamed""#)
        ),
    )
    .unwrap();
    let renamed = async {
        // Saved again now and then: a busy machine can start delivering file events late.
        for i in 0u32.. {
            if i % 10 == 0 {
                std::fs::write(
                    job.join("state.json"),
                    format!(r#"{{"name":"renamed","n":{i}}}"#),
                )
                .unwrap();
            }
            let snap = view.snapshot().await;
            if snap.is_some_and(|s| s.sessions.iter().any(|x| x.info.name == "renamed")) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), renamed)
        .await
        .expect("the rename is reported at once");
    agent.stop().await;
}

/// A server from before the Assistant was removed: it says things of it in its answers to reports,
/// and still sends its jobs. Those are refused at once and run nothing; everything else goes on.
#[tokio::test]
async fn an_older_servers_assistant_jobs_are_refused_and_the_rest_goes_on() {
    use axum::extract::{Path as Id, State};
    use axum::routing::{get, post};
    use axum::Json;
    use std::sync::Mutex;

    const SID: &str = "aaaa1111-0000-0000-0000-000000000001";
    #[derive(Default)]
    struct Old {
        queued: Mutex<Vec<Value>>,
        results: Mutex<std::collections::BTreeMap<String, Value>>,
        reports: Mutex<Vec<Value>>,
    }
    let queue = [
        json!({"kind": "judge", "session_id": SID, "stall": "question", "rules": "- Merge.",
            "care": "normal", "timeout_secs": 600, "named": true, "model": "sonnet",
            "examples": [{"question": "Merge?", "reply": "Yes"}]}),
        json!({"kind": "compare", "session_id": SID, "question": "Which?", "owner_text": "A",
            "would_text": "B"}),
        json!({"kind": "summarise", "profile": "default", "project": "acme/app", "input": {}}),
        json!({"kind": "peek", "session_id": SID, "shown": true, "salt": "0a1b"}),
        json!({"kind": "stop", "session_id": SID}),
    ];
    let queue = queue.into_iter().enumerate();
    let old = Arc::new(Old {
        queued: Mutex::new(
            queue
                .map(|(i, c)| json!({"id": format!("c{i}"), "command": c}))
                .collect(),
        ),
        ..Old::default()
    });
    let router = axum::Router::new()
        .route(
            "/fleet/v1/report",
            post(async |State(o): State<Arc<Old>>, Json(r): Json<Value>| {
                o.reports.lock().unwrap().push(r);
                Json(
                    json!({"assistant": {"needs_you": {"default": 2}, "paused": false,
                    "sessions": {SID: {"level": "safe", "care": "normal"}}}}),
                )
            }),
        )
        .route(
            "/fleet/v1/commands",
            get(async |State(o): State<Arc<Old>>| {
                let now = std::mem::take(&mut *o.queued.lock().unwrap());
                if now.is_empty() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                Json(now)
            }),
        )
        .route(
            "/fleet/v1/commands/{id}/result",
            post(
                async |State(o): State<Arc<Old>>, Id(id): Id<String>, Json(r): Json<Value>| {
                    o.results.lock().unwrap().insert(id, r);
                },
            ),
        )
        .with_state(old.clone());

    let joined = Server::new();
    let (fleet, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let fake = Fake::new();
    let job = fake.dir.path().join("config/jobs/aaaa1111");
    std::fs::create_dir_all(&job).unwrap();
    let transcript = fake.dir.path().join("t.jsonl");
    let typed = json!({"type": "user", "uuid": "u1", "timestamp": "2026-12-01T10:00:00Z",
        "origin": {"kind": "human"}, "message": {"content": "Use region B"}});
    std::fs::write(&transcript, format!("{typed}\n")).unwrap();
    let state = json!({"sessionId": SID, "state": "working", "linkScanPath": transcript});
    std::fs::write(job.join("state.json"), state.to_string()).unwrap();
    let mut cfg = join_and_configure(&joined, "mini", &fake, fleet.path(), repo.path()).await;
    cfg.report_every = Duration::from_millis(200);
    let material = tls::load_or_create(&joined.dir.path().join("tls"), None).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    cfg.server = format!(
        "https://127.0.0.1:{}",
        listener.local_addr().unwrap().port()
    );
    let tls = tls::server_config(&material).unwrap();
    let serving = tokio::spawn(async move {
        let _ = server::serve(listener, tls, router).await;
    });
    // What an agent from then kept of it.
    let status = fleet.path().join("assistant-status.json");
    std::fs::write(&status, "{}").unwrap();

    let agent = spawn_agent(cfg, &fake);
    eventually("every answer", || async {
        old.results.lock().unwrap().len() == 5
    })
    .await;
    let results = old.results.lock().unwrap().clone();
    for id in ["c0", "c1", "c2"] {
        assert_eq!(results[id]["ok"], false, "{results:?}");
        let why = results[id]["error"].as_str().unwrap();
        assert!(why.contains("Assistant was removed"), "{why}");
    }
    assert_eq!(results["c3"]["ok"], true, "{results:?}");
    let said = &results["c3"]["peek"]["owner_said"];
    assert_eq!(said["text"], "Use region B");
    assert!(said.get("lines").is_none(), "{said}");
    assert_eq!(results["c4"]["ok"], true, "{results:?}");
    let calls = fake.calls();
    assert!(calls.contains("|stop aaaa1111"), "{calls}");
    assert!(!calls.contains("|-p "), "no model run: {calls}");
    // It goes on reporting, and offers none of those jobs.
    let before = old.reports.lock().unwrap().len();
    eventually("more reports", || async {
        old.reports.lock().unwrap().len() > before
    })
    .await;
    let caps = old.reports.lock().unwrap()[0]["capabilities"].clone();
    let caps: Vec<&str> = caps
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(caps.contains(&"peek"));
    assert!(
        !caps
            .iter()
            .any(|c| c.starts_with("judge") || *c == "summarise"),
        "{caps:?}"
    );
    assert!(!status.exists(), "nothing keeps that file");
    agent.stop().await;
    serving.abort();
}

/// The agent checks a shell that has run for ten minutes and reports it by itself; not one of a
/// session tagged automated.
#[tokio::test]
async fn a_shell_that_waits_on_the_owner_flags_its_session() {
    let ids = ["aaaa1111", "bbbb2222"].map(|j| (j, format!("{j}-0000-0000-0000-000000000001")));
    let dir = Arc::new(tempfile::tempdir().unwrap());
    let db = dir.path().join("fleet.db");
    let tags = server::automated::AutomatedStore::open(&db).unwrap();
    tags.put(&ids[1].1, &Default::default()).unwrap();
    let settings = Settings {
        fleet_db: Some(db),
        ..Settings::default()
    };
    let server = Server::start_with(dir, 0, settings);
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    // Beside what the fake does: answer a check, and use the profile folder it is given.
    let script = format!(
        r#": > "$CLAUDE_CONFIG_DIR/.claude.json"
if [ "$1" = -p ]; then
  echo "check $*" | tr '\n' ' ' >> "$FAKE_DIR/checks.log"
  echo '{{"structured_output":{{"waits_on_owner":true,"sure":true,"what":"Plug in your phone"}}}}'
  exit
fi
{FAKE_CLAUDE}"#
    );
    std::fs::write(fake.dir.path().join("claude.sh"), script).unwrap();
    let since = pooltime::util::now_ms() - 20 * 60_000;
    let mut rows = Vec::new();
    for (job, sid) in &ids {
        rows.push(
            json!({"id": job, "sessionId": sid, "name": job, "cwd": repo.path(),
            "kind": "background", "state": "working", "status": "busy", "pid": 4343}),
        );
        let dir = fake.dir.path().join("config/jobs").join(job);
        std::fs::create_dir_all(&dir).unwrap();
        let state = json!({"sessionId": sid, "state": "working", "tempo": "idle", "fan": [
            {"id": format!("b-{job}"), "kind": "shell", "label": format!("./wait-{job}.sh"),
             "startedAt": since}]});
        std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
    }
    let listing = Value::Array(rows).to_string();
    std::fs::write(fake.dir.path().join("agents.json"), listing).unwrap();

    let mut cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    cfg.report_every = Duration::from_millis(200);
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    let flag = || async {
        let snap = view.snapshot().await?;
        let s = snap
            .sessions
            .into_iter()
            .find(|s| s.info.session_id == ids[0].1)?;
        s.info.needs_you
    };
    eventually("the flag", || async { flag().await.is_some() }).await;
    let flag = flag().await.unwrap();
    assert_eq!(
        (flag.what.as_str(), flag.since),
        ("Plug in your phone", since)
    );
    assert_eq!(flag.shell_id.as_deref(), Some("b-aaaa1111"));
    assert!(flag.blocked, "it has nothing else to do");
    // Time for the other one's check, if there were one.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let checks = std::fs::read_to_string(fake.dir.path().join("checks.log")).unwrap();
    assert_eq!(checks.matches("check -p").count(), 1, "{checks}");
    assert!(checks.contains("./wait-aaaa1111.sh"));
    agent.stop().await;
}

#[tokio::test]
async fn agent_reports_pins_prs_and_creation_time_and_serves_pin() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let config = fake.dir.path().join("config");
    let job = config.join("jobs/aaaa1111");
    std::fs::create_dir_all(&job).unwrap();
    let transcript = fake.dir.path().join("transcript.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"pr-link\",\"prNumber\":12,\"prUrl\":\"https://github.com/acme/app/pull/12\",\"prRepository\":\"acme/app\",\"timestamp\":\"2026-11-30T10:00:00.000Z\"}\n",
    )
    .unwrap();
    std::fs::write(
        job.join("state.json"),
        json!({"createdAt": "2026-11-30T21:42:11.123Z", "linkScanPath": transcript}).to_string(),
    )
    .unwrap();
    std::fs::write(config.join("jobs/pins.json"), r#"["other","aaaa1111"]"#).unwrap();
    std::fs::write(
        config.join("gh-pr-status-cache.json"),
        r#"{"https://github.com/acme/app/pull/12":{"number":12,"title":"Add it","state":"DRAFT","checks":{"passed":2,"failed":0,"pending":1}}}"#,
    )
    .unwrap();

    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    let sid = "aaaa1111-0000-0000-0000-000000000001";
    eventually("agent report", || async { has_session(&view, sid).await }).await;

    let snap = view.snapshot().await.unwrap();
    assert!(snap.machines[0].capabilities.iter().any(|c| c == "pin"));
    let s = &snap.sessions[0].info;
    assert!(s.pinned);
    assert_eq!(s.created_at, Some(1_796_074_931_123));
    assert_eq!(s.prs.len(), 1);
    assert_eq!(s.prs[0].number, 12);
    assert_eq!(s.prs[0].title, "Add it");
    assert_eq!(s.prs[0].state, "draft");
    assert_eq!(s.prs[0].checks_passed, 2);
    assert_eq!(s.pr.as_ref().map(|p| p.number), Some(12));

    let out = view
        .post(
            &format!("/fleet/v1/sessions/{sid}/pin"),
            json!({"pinned": false}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    let pins: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(config.join("jobs/pins.json")).unwrap())
            .unwrap();
    assert_eq!(pins, ["other"]);
    eventually("unpinned in the fleet", || async {
        view.snapshot()
            .await
            .is_some_and(|s| !s.sessions[0].info.pinned)
    })
    .await;
    agent.stop().await;
}

#[tokio::test]
async fn agent_serves_rename_order_and_reply_and_reports_the_changes() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let config = fake.dir.path().join("config");
    let job = config.join("jobs/aaaa1111");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(
        job.join("state.json"),
        json!({"name": "first", "state": "working", "keep": {"me": 1}}).to_string(),
    )
    .unwrap();
    std::fs::write(job.join("stateOrder"), "100").unwrap();

    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    let sid = "aaaa1111-0000-0000-0000-000000000001";
    eventually("agent report", || async { has_session(&view, sid).await }).await;
    let snap = view.snapshot().await.unwrap();
    for c in ["rename", "order", "reply"] {
        assert!(snap.machines[0].capabilities.iter().any(|x| x == c), "{c}");
    }
    assert_eq!(snap.sessions[0].info.order, Some(100));

    let out = view
        .post(
            &format!("/fleet/v1/sessions/{sid}/rename"),
            json!({"name": "renamed"}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    let out = view
        .post(
            &format!("/fleet/v1/sessions/{sid}/order"),
            json!({"order": 1_796_109_999_999u64}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    eventually("rename and order in the fleet", || async {
        view.snapshot().await.is_some_and(|s| {
            s.sessions[0].info.name == "renamed"
                && s.sessions[0].info.order == Some(1_796_109_999_999)
        })
    })
    .await;
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(job.join("state.json")).unwrap()).unwrap();
    assert_eq!(
        state,
        json!({"name": "renamed", "state": "working", "keep": {"me": 1}, "nameSource": "user"})
    );

    // No background service listens for the fake's config dir: the reply is queued as the next
    // prompt and the session restarted to deliver it.
    let out = view
        .post(
            &format!("/fleet/v1/sessions/{sid}/reply"),
            json!({"text": "keep going"}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    let state: Value =
        serde_json::from_str(&std::fs::read_to_string(job.join("state.json")).unwrap()).unwrap();
    assert_eq!(state["queuedPrompt"], "keep going");
    assert!(fake
        .calls()
        .lines()
        .any(|l| l.ends_with("|respawn aaaa1111")));

    // A name with a control character is refused by the server already (and by the agent).
    let out = view
        .post(
            "/fleet/v1/sessions/aaaa1111-0000-0000-0000-000000000001/rename",
            json!({"name": "x\u{7}y"}),
        )
        .await;
    assert!(
        out["error"].as_str().is_some_and(|e| e.contains("control")),
        "{out}"
    );
    agent.stop().await;
}

#[tokio::test]
async fn dispatch_to_a_repo_that_vanished_returns_an_error_result() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;
    // Reported while it exists; gone by the time the command arrives.
    std::fs::remove_dir(repo.path()).unwrap();
    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "n", "prompt": "p", "machine": "mini"}),
        )
        .await;
    assert_eq!(out["result"]["ok"], false, "{out}");
    assert!(out["result"]["error"].as_str().unwrap().contains("app"));
    assert!(!fake.calls().contains("--bg"));
    agent.stop().await;
}

#[tokio::test]
async fn agent_survives_a_server_restart_and_reports_again() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("first report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;

    let server = server.restart();
    let view = View {
        base: server.base.clone(),
        ..view
    };
    eventually("report after restart", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;
    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "n", "prompt": "p"}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    agent.stop().await;
}

#[tokio::test]
async fn join_refuses_a_view_code_and_a_bad_fingerprint() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let err = agent::join(fleet.path(), &server.code(Role::View, "laptop"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not a machine"), "{err:#}");
    assert!(!AgentConfig::path(fleet.path()).exists());

    let jc = pooltime::fleet::server::auth::JoinCode::pinned(&server.base, &"00".repeat(32), "x");
    assert!(agent::join(fleet.path(), &jc.encode()).await.is_err());
    assert!(!AgentConfig::path(fleet.path()).exists());

    // A system-trust code for a server that presents its own self-signed certificate is refused
    // at the handshake: the secret never reaches it and nothing is saved.
    let secret =
        pooltime::fleet::server::auth::JoinCode::decode(&server.code(Role::Machine, "mini"))
            .unwrap()
            .code;
    let jc = pooltime::fleet::server::auth::JoinCode::system(
        &server.base.replace("127.0.0.1", "localhost"),
        &secret,
    );
    let err = agent::join(fleet.path(), &jc.encode()).await.unwrap_err();
    assert!(format!("{err:#}").contains("certificate"), "{err:#}");
    assert!(!AgentConfig::path(fleet.path()).exists());
}

#[tokio::test]
async fn set_takes_claude_as_one_string_and_keeps_later_flags() {
    let server = Server::new();
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    agent::join(&fleet, &server.code(Role::Machine, "mini"))
        .await
        .unwrap();
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.stdin(std::process::Stdio::null())
        .env("POOLTIME_HOME", home.path())
        .args([
            "agent",
            "set",
            "--claude",
            "/opt/cc --flag",
            "--ssh",
            "me@mini",
            "--repo",
            "demo=/tmp/demo",
            "--probe",
            "echo 1",
        ]);
    let out = procs::output(&mut c);
    assert!(out.status.success(), "{out:?}");
    let cfg = AgentConfig::load(&fleet).unwrap();
    assert_eq!(cfg.claude, ["/opt/cc", "--flag"]);
    assert_eq!(cfg.ssh.as_deref(), Some("me@mini"));
    assert_eq!(cfg.repos.get("demo").map(String::as_str), Some("/tmp/demo"));
    assert_eq!(cfg.custom_probe, Some(vec!["echo".into(), "1".into()]));
}

#[tokio::test]
async fn set_project_color_saves_colors_and_refuses_an_unknown_one() {
    let server = Server::new();
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    agent::join(&fleet, &server.code(Role::Machine, "mini"))
        .await
        .unwrap();
    let set = |args: &[&str]| {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.stdin(std::process::Stdio::null())
            .env("POOLTIME_HOME", home.path())
            .args(["agent", "set"])
            .args(args);
        procs::output(&mut c)
    };
    let out = set(&[
        "--project-color",
        "/x/example-app=green",
        "--project-color",
        "/x/b=cyan",
    ]);
    assert!(out.status.success(), "{out:?}");
    let cfg = AgentConfig::load(&fleet).unwrap();
    assert_eq!(
        cfg.colors.get("/x/example-app").map(String::as_str),
        Some("green")
    );
    assert_eq!(cfg.colors.len(), 2);
    let out = set(&["--project-color", "/x/example-app=mauve"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("mauve"),
        "{out:?}"
    );
    assert_eq!(AgentConfig::load(&fleet).unwrap().colors.len(), 2);
    let out = set(&["--project-color", ""]);
    assert!(out.status.success(), "{out:?}");
    assert!(AgentConfig::load(&fleet).unwrap().colors.is_empty());
}

#[test]
fn set_fleet_login_saves_it_and_auto_unsets_it() {
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    let text =
        "server = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"mini\"\ncert = \"/c\"\n";
    std::fs::write(AgentConfig::path(&fleet), text).unwrap();
    let set = |args: &[&str]| {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.stdin(std::process::Stdio::null())
            .env("POOLTIME_HOME", home.path())
            .args(["agent", "set"])
            .args(args);
        procs::output(&mut c).status.success()
    };
    let now = || AgentConfig::load(&fleet).unwrap().secrets.fleet_login;
    assert!(set(&["--role", "light", "--fleet-login", "on"]));
    assert_eq!(now(), Some(true));
    assert!(set(&["--capacity", "16"]));
    assert_eq!(now(), Some(true), "left as it is by another change");
    assert!(set(&["--fleet-login", "off"]));
    assert_eq!(now(), Some(false));
    assert!(set(&["--fleet-login", "auto"]));
    assert_eq!(now(), None);
    assert!(!set(&["--fleet-login", "yes"]));
}

#[test]
fn set_prompts_edits_only_those_keys_and_says_when_they_count() {
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    let text =
        "# my machine\nserver = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"mini\"\n\
                cert = \"/c\"\n\n[prompts]  # ask\nanswers = false  # views\n";
    std::fs::write(AgentConfig::path(&fleet), text).unwrap();
    let set = |args: &[&str]| {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.stdin(std::process::Stdio::null())
            .env("POOLTIME_HOME", home.path())
            .args(["agent", "set"])
            .args(args);
        procs::output(&mut c)
    };
    let said = |o: &std::process::Output| String::from_utf8_lossy(&o.stdout).to_string();
    let out = set(&[
        "--own-worktrees",
        "acme/shop,acme/api",
        "--prompt-answers",
        "on",
    ]);
    assert!(out.status.success(), "{out:?}");
    let now = std::fs::read_to_string(AgentConfig::path(&fleet)).unwrap();
    assert!(
        now.starts_with("# my machine\n") && now.contains("# ask"),
        "{now}"
    );
    assert!(now.contains("answers = true  # views"), "{now}");
    let p = AgentConfig::load(&fleet).unwrap().prompts;
    assert!(p.answers && !p.own_worktrees.is_off());
    let (o, e) = (said(&out), String::from_utf8_lossy(&out.stderr).to_string());
    assert!(
        o.contains("acme/shop, acme/api") && o.contains("no restart"),
        "{o}"
    );
    assert!(
        o.contains(
            "at once if the agent was started with it on, otherwise after the agent restarts"
        ),
        "{o}"
    );
    assert!(
        !o.contains("next time the agent starts") && !e.contains("warning"),
        "{o}{e}"
    );
    // `all` warns about other people's pull requests.
    let out = set(&["--own-worktrees", "all"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        said(&out).contains("somebody else's pull request"),
        "{out:?}"
    );
    let out = set(&["--own-worktrees", "off", "--prompt-answers", "off"]);
    assert!(out.status.success(), "{out:?}");
    let p = AgentConfig::load(&fleet).unwrap().prompts;
    assert!(p.own_worktrees.is_off() && !p.answers);
    // Something that is no project is refused, and the file stays.
    let before = std::fs::read_to_string(AgentConfig::path(&fleet)).unwrap();
    let out = set(&["--own-worktrees", "acme/shop,shop"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("`shop` is no GitHub project"),
        "{out:?}"
    );
    assert_eq!(
        std::fs::read_to_string(AgentConfig::path(&fleet)).unwrap(),
        before
    );
    assert!(!set(&["--prompt-answers", "maybe"]).status.success());
}

/// `pooltime agent ARGS` with a temporary home and no output.
fn spawn_cli(home: &Path, args: &[&str]) -> std::process::Child {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
    c.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .env("POOLTIME_HOME", home)
        .env("HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .arg("agent")
        .args(args);
    c.spawn().unwrap()
}

/// Each of `commands` is started with the lock on `agent.toml` held and is still waiting for it a moment later
/// (one that wasn't would be saving a config it had read before the change below); then the file changes under
/// them, the lock is let go, and every command's change and the one made meanwhile are all there. No race: the
/// order is the test's. On code with no lock, a command is done within the moment, and the test says so.
fn commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
    commands: &[&[&str]],
    changed: impl Fn(&AgentConfig) -> bool,
    done: impl Fn(&AgentConfig) -> bool,
) {
    use pooltime::fleet::agent::config::OwnWorktrees;
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    std::fs::create_dir_all(&fleet).unwrap();
    let mut cfg = AgentConfig::new(
        "https://fleet.example".into(),
        "t".into(),
        "mini".into(),
        "cert.pem".into(),
    );
    cfg.prompts.own_worktrees = OwnWorktrees::All(true);
    cfg.prompts.answers = true;
    cfg.credentials.adopt = true;
    cfg.mcp_broker.adopt = true;
    cfg.share.server = true;
    cfg.save(&fleet).unwrap();
    // The first start of a new binary can take seconds on a Mac (the system looks at it): not part of the wait.
    let _ = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"))
        .arg("--version")
        .output();
    let lock = AgentConfig::lock(&fleet).unwrap().unwrap();
    let mut children: Vec<_> = commands.iter().map(|a| spawn_cli(home.path(), a)).collect();
    // Long enough for a command that doesn't wait to be done (a few ms), and no test of the other kind.
    std::thread::sleep(Duration::from_millis(1000));
    for (c, args) in children.iter_mut().zip(commands) {
        assert!(
            c.try_wait().unwrap().is_none(),
            "{args:?} did not wait for the lock on agent.toml"
        );
    }
    // The change of another command (`agent set --own-worktrees off`, say), made as the file is.
    let mut other = AgentConfig::load(&fleet).unwrap();
    other.prompts.own_worktrees = OwnWorktrees::All(false);
    other.prompts.answers = false;
    other.save(&fleet).unwrap();
    drop(lock);
    for (c, args) in children.iter_mut().zip(commands) {
        assert!(c.wait().unwrap().success(), "{args:?}");
    }
    let cfg = AgentConfig::load(&fleet).unwrap();
    assert!(
        changed(&cfg),
        "the change made meanwhile is gone: {:?}",
        cfg.prompts
    );
    assert!(done(&cfg), "the command's own change is gone");
}

fn own_worktrees_and_answers_are_off(c: &AgentConfig) -> bool {
    c.prompts.own_worktrees.is_off() && !c.prompts.answers
}

#[test]
fn set_waits_for_the_lock_and_keeps_what_was_changed_meanwhile() {
    // An edit in place, a full rewrite, and the other way round: the three of them at once.
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["set", "--prompt-answers", "on"]],
        |c| c.prompts.own_worktrees.is_off(),
        |c| c.prompts.answers,
    );
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["set", "--own-worktrees", "acme/shop", "--peers", "off"]],
        |c| !c.prompts.answers,
        |c| !c.peers.enabled && !c.prompts.own_worktrees.is_off(),
    );
}

#[test]
fn two_sets_at_once_keep_both_changes() {
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[
            &["set", "--peers", "off"],
            &["set", "--auto-respawn", "off"],
        ],
        own_worktrees_and_answers_are_off,
        |c| !c.peers.enabled && !c.respawn.enabled,
    );
}

#[test]
fn credentials_adopt_auto_waits_for_the_lock() {
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["credentials", "adopt", "--auto", "off"]],
        own_worktrees_and_answers_are_off,
        |c| !c.credentials.adopt,
    );
}

#[test]
fn mcp_adopt_auto_waits_for_the_lock() {
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["mcp", "adopt", "--auto", "off"]],
        own_worktrees_and_answers_are_off,
        |c| !c.mcp_broker.adopt,
    );
}

#[test]
fn mcp_use_waits_for_the_lock() {
    use pooltime::fleet::agent::mcp::BrokerMode;
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["mcp", "use", "off"]],
        own_worktrees_and_answers_are_off,
        |c| c.mcp_broker.mode == BrokerMode::Off,
    );
}

#[test]
fn share_server_waits_for_the_lock() {
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["share", "--server", "--seed"]],
        own_worktrees_and_answers_are_off,
        |c| c.share.server && c.share.seed,
    );
}

#[test]
fn share_off_waits_for_the_lock() {
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["share", "--off"]],
        own_worktrees_and_answers_are_off,
        |c| !c.share.server,
    );
}

#[test]
fn share_secrets_profile_waits_for_the_lock() {
    commands_wait_for_the_lock_and_keep_a_change_made_meanwhile(
        &[&["share", "--secrets-profile", "claude-x"]],
        own_worktrees_and_answers_are_off,
        |c| c.share.secrets_profile == "claude-x",
    );
}

/// A join that finds the file in use fails before it redeems the code: the code still works, and the machine's
/// token and certificate are as they were.
#[tokio::test]
async fn join_with_the_lock_held_fails_before_it_spends_the_code() {
    let server = Server::new();
    let home = tempfile::tempdir().unwrap();
    let fleet = home.path().join("fleet");
    agent::join(&fleet, &server.code(Role::Machine, "mini"))
        .await
        .unwrap();
    let before = std::fs::read(AgentConfig::path(&fleet)).unwrap();
    let cert = std::fs::read(fleet.join("agent-server.pem")).unwrap();
    let code = server.code(Role::Machine, "mini");
    let lock = AgentConfig::lock(&fleet).unwrap().unwrap();
    let err = agent::join_within(&fleet, &code, Duration::from_millis(200))
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("nothing was changed"),
        "{err:#}"
    );
    assert_eq!(std::fs::read(AgentConfig::path(&fleet)).unwrap(), before);
    assert_eq!(std::fs::read(fleet.join("agent-server.pem")).unwrap(), cert);
    drop(lock);
    // The code was not spent, so it joins now, and the old token is gone only now.
    let (cfg, _) = agent::join(&fleet, &code).await.unwrap();
    assert_ne!(
        std::fs::read(AgentConfig::path(&fleet)).unwrap(),
        before,
        "{:?}",
        cfg.machine
    );
}

#[test]
fn setup_writes_env_keeping_other_settings_and_never_prints_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("claude");
    std::fs::create_dir(&cfg).unwrap();
    std::fs::write(
        cfg.join("settings.json"),
        "{\n  \"zeta\": 1,\n  \"env\": {\n    \"KEEP\": \"yes\"\n  },\n  \"alpha\": [true]\n}\n",
    )
    .unwrap();
    let token_file = dir.path().join("token");
    std::fs::write(&token_file, "sekrit-token\n").unwrap();
    let home = dir.path().join("home");
    let args = |base: &str| {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_pooltime"));
        c.stdin(std::process::Stdio::null())
            .env("POOLTIME_HOME", &home)
            .args(["agent", "setup", "--base-url", base, "--auth-token-file"])
            .arg(&token_file)
            .arg("--claude-config-dir")
            .arg(&cfg);
        c
    };

    let mut c = args("http://127.0.0.1:9");
    let out = procs::output(&mut c);
    assert!(out.status.success(), "{out:?}");
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!shown.contains("sekrit-token"));
    let text = std::fs::read_to_string(cfg.join("settings.json")).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["env"]["KEEP"], "yes");
    assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:9");
    assert_eq!(v["env"]["ANTHROPIC_AUTH_TOKEN"], "sekrit-token");
    assert!(text.find("zeta").unwrap() < text.find("env").unwrap());
    assert!(text.find("env").unwrap() < text.find("alpha").unwrap());

    let mut c = args("http://127.0.0.1:9");
    let out = procs::output(&mut c);
    assert!(out.status.success());
    assert_eq!(
        std::fs::read_to_string(cfg.join("settings.json")).unwrap(),
        text
    );
    // The fleet dir holds only the endpoint it pointed at (so the profile counts as pooled),
    // never the token.
    let names: Vec<String> = std::fs::read_dir(home.join("fleet"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["setup-endpoints.json"]);
    let recorded = std::fs::read_to_string(home.join("fleet/setup-endpoints.json")).unwrap();
    assert!(recorded.contains("http://127.0.0.1:9") && !recorded.contains("sekrit-token"));
    // The profile is recorded as pointed at that pool, so its status line reports the pool
    // there (as after `connect --remote`), again without the token.
    let records = || -> Value {
        serde_json::from_str(
            &std::fs::read_to_string(home.join("run/remote-profiles.json")).unwrap(),
        )
        .unwrap()
    };
    let r = records();
    assert_eq!(r["profiles"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["profiles"][0]["id"], "claude");
    assert_eq!(r["profiles"][0]["base_url"], "http://127.0.0.1:9");
    assert!(!r.to_string().contains("sekrit-token"));

    // A pool root given with a trailing slash is written (and recorded) in its normal form.
    let mut c = args("http://127.0.0.1:10/");
    let out = procs::output(&mut c);
    assert!(out.status.success(), "{out:?}");
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(v["env"]["ANTHROPIC_BASE_URL"], "http://127.0.0.1:10");
    let r = records();
    assert_eq!(r["profiles"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["profiles"][0]["base_url"], "http://127.0.0.1:10");
}

/// GET the view link `base` + `path` (resolved) with `range` (none when empty): the status, the
/// `Content-Range` and the body.
async fn r_ranges(
    base: &str,
    path: &std::path::Path,
    range: &str,
) -> (u16, Option<String>, Vec<u8>) {
    let url = format!("{base}{}", path.canonicalize().unwrap().display());
    let mut req = reqwest::Client::new().get(url);
    if !range.is_empty() {
        req = req.header("range", range);
    }
    let r = req.send().await.unwrap();
    let cr = r
        .headers()
        .get("content-range")
        .map(|v| v.to_str().unwrap().to_owned());
    assert_eq!(r.headers()["accept-ranges"], "bytes");
    (r.status().as_u16(), cr, r.bytes().await.unwrap().to_vec())
}

#[tokio::test]
async fn a_view_link_serves_a_remote_repo_file_and_refuses_others() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join("build")).unwrap();
    std::fs::write(repo.path().join("build/shot.png"), b"\x89PNG fake").unwrap();
    let fake = Fake::new();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        view.snapshot()
            .await
            .is_some_and(|s| !s.machines.is_empty())
    })
    .await;

    let cert = fleet.path().join("view.pem");
    std::fs::write(
        &cert,
        tls::join_trust(&server.base, &server.fingerprint)
            .await
            .unwrap(),
    )
    .unwrap();
    let client =
        pooltime::fleet::view::client::Client::new(&pooltime::fleet::view::client::ViewConfig {
            server: server.base.clone(),
            token: server.view_token("laptop").await,
            name: "laptop".into(),
            cert,
            trust: Default::default(),
        })
        .unwrap();
    let links = pooltime::fleet::view::links::serve(client).unwrap();
    // No session shown: only the repos and temp folders.
    let base = links.base("mini", "").unwrap();
    let get = |path: std::path::PathBuf| {
        let url = format!("{base}{}", path.canonicalize().unwrap().display());
        async move { reqwest::get(url).await.unwrap() }
    };
    let r = get(repo.path().join("build/shot.png")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(&r.bytes().await.unwrap()[..], b"\x89PNG fake");
    assert_eq!(
        r_ranges(&base, &repo.path().join("build/shot.png"), "bytes=1-3").await,
        (206, Some("bytes 1-3/9".into()), b"PNG".to_vec())
    );
    // A recording comes in parts through the fleet, the agent reading only what is asked.
    let clip: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    std::fs::write(repo.path().join("build/clip.mp3"), &clip).unwrap();
    let whole = r_ranges(&base, &repo.path().join("build/clip.mp3"), "").await;
    assert_eq!((whole.0, whole.1, whole.2.len()), (200, None, clip.len()));
    assert_eq!(whole.2, clip);
    let tail = r_ranges(&base, &repo.path().join("build/clip.mp3"), "bytes=-100").await;
    assert_eq!(
        tail,
        (
            206,
            Some("bytes 4900-4999/5000".into()),
            clip[4900..].to_vec()
        )
    );
    // A file that is never under a repo or a temp folder (the checkout itself may be, in CI or a
    // worktree under $TMPDIR).
    let r = get(std::path::PathBuf::from("/etc/hosts")).await;
    assert_eq!(r.status(), 404, "outside the repos and temp folders");
    agent.stop().await;
}

#[tokio::test]
async fn a_dispatch_answers_with_its_new_session_which_reports_carry_its_ref() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    std::fs::write(fake.dir.path().join("write-state"), "").unwrap();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    let agent = spawn_agent(cfg, &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;
    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "new", "prompt": "go", "client_ref": "v1-7"}),
        )
        .await;
    assert_eq!(out["result"]["ok"], true, "{out}");
    let row = &out["result"]["session"];
    assert_eq!(row["session_id"], "bbbb2222-0000-0000-0000-000000000002");
    assert_eq!(row["job_id"], "bbbb2222");
    assert_eq!(row["client_ref"], "v1-7");
    // Listed at once, and the agent's own reports (the fake lists it in `/r`) keep the ref.
    let snap = view.snapshot().await.unwrap();
    let new = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == "bbbb2222-0000-0000-0000-000000000002")
        .expect("listed from the answer");
    assert_eq!(new.info.client_ref.as_deref(), Some("v1-7"));
    eventually("a report carrying the ref", || async {
        view.snapshot().await.is_some_and(|snap| {
            snap.sessions
                .iter()
                .any(|s| s.info.client_ref.as_deref() == Some("v1-7") && s.info.cwd == "/r")
        })
    })
    .await;
    // A bad ref is refused before anything runs.
    let out = view
        .post(
            "/fleet/v1/dispatch",
            json!({"repo": "app", "name": "n", "prompt": "p", "client_ref": "../x"}),
        )
        .await;
    assert!(
        out["error"]
            .as_str()
            .is_some_and(|e| e.contains("client_ref")),
        "{out}"
    );
    agent.stop().await;
}

#[tokio::test]
async fn a_dispatch_handed_out_again_after_a_restart_is_answered_not_run_again() {
    let server = Server::new();
    let fleet = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let fake = Fake::new();
    let cfg = join_and_configure(&server, "mini", &fake, fleet.path(), repo.path()).await;
    // A first agent run reports the machine, then stops.
    let first = spawn_agent(cfg.clone(), &fake);
    let view = View::new(&server).await;
    eventually("agent report", || async {
        has_session(&view, "aaaa1111-0000-0000-0000-000000000001").await
    })
    .await;
    first.stop().await;

    // A dispatch goes out to a poll (the agent that took it is gone without answering).
    let pending = {
        let view = View {
            client: view.client.clone(),
            base: view.base.clone(),
            token: view.token.clone(),
        };
        tokio::spawn(async move {
            view.post(
                "/fleet/v1/dispatch",
                json!({"repo": "app", "name": "n", "prompt": "p", "machine": "mini"}),
            )
            .await
        })
    };
    let machine = tls::pinned_client(&std::fs::read_to_string(&cfg.cert).unwrap()).unwrap();
    let mut taken = Vec::new();
    for _ in 0..50 {
        taken = machine
            .get(format!("{}/fleet/v1/commands?wait=1&ack=", server.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&cfg.token)
            .send()
            .await
            .unwrap()
            .json::<Vec<pooltime::fleet::proto::QueuedCommand>>()
            .await
            .unwrap();
        if !taken.is_empty() {
            break;
        }
    }
    assert_eq!(taken.len(), 1);
    // ... after it had started the session and kept the answer in its ledger.
    let ledger = agent::ledger::Ledger::new(fleet.path());
    assert_eq!(ledger.claim(&taken[0].id), agent::ledger::Claim::Run);
    let kept = pooltime::fleet::proto::CommandResult {
        ok: true,
        job_id: Some("cccc3333".into()),
        session_id: Some("cccc3333-0000-0000-0000-000000000003".into()),
        ..Default::default()
    };
    ledger.record(&taken[0].id, &kept);

    // The restarted agent gets it again (never acked) and answers from the ledger.
    let second = spawn_agent(cfg, &fake);
    let out = tokio::time::timeout(Duration::from_secs(20), pending)
        .await
        .expect("answered")
        .unwrap();
    assert_eq!(out["result"]["job_id"], "cccc3333", "{out}");
    assert!(!fake.calls().contains("--bg"), "{}", fake.calls());
    second.stop().await;
}
