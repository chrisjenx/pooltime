//! The end-to-end move rig: a real fleet server, two real agents (`laptop`, local, and
//! `mini-1`, remote) each in a thread and runtime of its own, real Claude Code in a temporary
//! profile per machine, answered by the fake upstream, and real git (a bare "remote" and one
//! checkout of it per machine). Everything lives under one temporary folder.
//!
//! Safety: each profile is `<tmp>/<machine>/.claude-e2e`, passed to every `claude` as
//! `CLAUDE_CONFIG_DIR`; the real profiles, `~/.pooltime` and the keychain are never named. Each
//! profile's Claude Code background service is stopped when the rig is dropped, also when a test
//! fails.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pooltime::fleet::agent::{self, AgentConfig};
use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::proto::MachineLocation;
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::moves::MoveTiming;
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use crate::fleet_agent::{Server, View};
use crate::support::fake_anthropic::{FakeAnthropic, Recorded, Reply};

/// The profile folder's name on both machines: its id (`claude-e2e`) is the session's profile,
/// so both machines serve it.
pub const PROFILE: &str = ".claude-e2e";

/// How long a whole move may take: the source looks at a winding-down session every 5 s and
/// real Claude Code starts, stops and resumes sessions.
pub const MOVE_WAIT: Duration = Duration::from_secs(240);

/// How long a session may take to start and answer, or to show up somewhere.
pub const SESSION_WAIT: Duration = Duration::from_secs(90);

/// What the wind-down message starts with (`moves::source::WIND_DOWN`).
const WIND_DOWN_START: &str = "This session is about to move to another machine.";

/// The handover a session gives unless a test sets another.
pub const HANDOVER: &str = "Handover: nothing was running; nothing to start again.";

/// The `claude` on `PATH`, as an absolute path.
pub fn claude_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("claude"))
        .find(|p| p.is_file())
}

/// Which reply the fake model gives to a request: the handover for the wind-down message (the
/// request's last user message), "ok" for anything else.
pub fn reply_text(request: &Value, handover: &str) -> String {
    let last_user = request["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"));
    let text = match last_user.map(|m| &m["content"]) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    if text.contains(WIND_DOWN_START) {
        handover.to_owned()
    } else {
        "ok".to_owned()
    }
}

fn event(name: &str, data: Value) -> (Duration, String) {
    (Duration::ZERO, format!("event: {name}\ndata: {data}\n\n"))
}

/// A whole answer of `text`, streamed or not as asked.
fn answer(text: &str, stream: bool) -> Reply {
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    if !stream {
        return Reply::json(
            200,
            &json!({"id": "msg_e", "type": "message", "role": "assistant", "model": "claude",
                    "content": [{"type": "text", "text": text}], "stop_reason": "end_turn",
                    "usage": usage}),
        );
    }
    Reply::sse(vec![
        event(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_e", "type": "message",
                   "role": "assistant", "model": "claude", "content": [], "usage": usage}}),
        ),
        event(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "text", "text": ""}}),
        ),
        event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "text_delta", "text": text}}),
        ),
        event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        event(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                   "usage": {"output_tokens": 1}}),
        ),
        event("message_stop", json!({"type": "message_stop"})),
    ])
}

/// `git -C dir args`, with a fixed identity and no signing; its trimmed output.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_raw(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// [`git`], whatever its exit status.
pub fn git_raw(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut c = pooltime::fleet::git::command();
    c.arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args);
    crate::support::procs::output(&mut c)
}

pub fn write(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

pub fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// The last `n` lines of a file, or a note that it is missing.
fn tail(p: &Path, n: usize) -> String {
    match std::fs::read_to_string(p) {
        Ok(s) => {
            let lines: Vec<&str> = s.lines().collect();
            lines[lines.len().saturating_sub(n)..].join("\n")
        }
        Err(e) => format!("({}: {e})", p.display()),
    }
}

/// A running agent: its own thread and runtime, as in a process of its own; its log lines go
/// to its own file.
struct Running {
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

fn launch(cfg: AgentConfig, cli: ClaudeCli, log: &Path) -> Running {
    let file = Arc::new(
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap(),
    );
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_env_filter(tracing_subscriber::EnvFilter::new("info,pooltime=debug"))
            .with_writer(file)
            .finish(),
    );
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _guard = tracing::dispatcher::set_default(&dispatch);
        let on_start = dispatch.clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || {
                // Every thread of this runtime (blocking ones too) logs to this agent's file.
                std::mem::forget(tracing::dispatcher::set_default(&on_start));
            })
            .build()
            .unwrap();
        rt.block_on(async {
            if let Err(e) = agent::run(cfg, cli, async {
                let _ = rx.await;
            })
            .await
            {
                tracing::error!("the agent stopped: {e:#}");
            }
        });
        rt.shutdown_timeout(Duration::from_secs(5));
    });
    Running { stop, thread }
}

/// One machine: its folder, Claude Code profile, checkout (unless it has none), fleet folder,
/// agent and log.
pub struct Machine {
    pub name: String,
    /// Its Claude Code profile (`CLAUDE_CONFIG_DIR`).
    pub config: PathBuf,
    /// Its checkout of the repo `app`, when it has one.
    pub repo: Option<PathBuf>,
    pub fleet: PathBuf,
    pub log: PathBuf,
    pub cli: ClaudeCli,
    cfg: AgentConfig,
    running: Option<Running>,
}

impl Machine {
    pub fn repo(&self) -> &Path {
        self.repo.as_deref().expect("this machine has the repo")
    }

    /// Start the agent (it must not be running).
    pub fn start(&mut self) {
        assert!(self.running.is_none());
        self.running = Some(launch(self.cfg.clone(), self.cli.clone(), &self.log));
    }

    /// `claude agents --json --all` in this profile, parsed (an empty list when it fails).
    pub fn agents(&self) -> Vec<Value> {
        let out = std::process::Command::new(&self.cli.argv[0])
            .args(["agents", "--json", "--all"])
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .stdin(std::process::Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => serde_json::from_slice(&o.stdout).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// The session's row in `claude agents` here.
    pub fn row(&self, sid: &str) -> Option<Value> {
        self.agents()
            .into_iter()
            .find(|r| r["sessionId"] == sid || r["id"].as_str().is_some_and(|j| sid.starts_with(j)))
    }

    /// Trust `dir` in this profile, as accepting Claude Code's trust prompt there does (it
    /// looks at the exact folder, not its parents).
    pub fn trust(&self, dir: &Path) {
        let file = self.config.join(".claude.json");
        let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
        v["projects"][dir.to_string_lossy().as_ref()] = json!({"hasTrustDialogAccepted": true});
        std::fs::write(&file, v.to_string()).unwrap();
    }

    /// The agent's record of move `id`.
    pub fn record(&self, id: &str) -> Option<Value> {
        let bytes = std::fs::read(self.fleet.join(format!("moves/{id}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// The session's transcript in this profile.
    pub fn transcript(&self, sid: &str) -> Option<PathBuf> {
        pooltime::fleet::agent::moves::conversation::find(&self.config, sid)
    }

    fn dump(&self) -> String {
        let records: Vec<String> = std::fs::read_dir(self.fleet.join("moves"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| format!("{}: {}", e.file_name().to_string_lossy(), read(&e.path())))
            .collect();
        format!(
            "--- {name}: claude agents\n{agents}\n--- {name}: move records\n{records}\n--- {name}: \
             agent log (last 200 lines)\n{log}\n",
            name = self.name,
            agents = serde_json::to_string_pretty(&self.agents()).unwrap_or_default(),
            records = records.join("\n"),
            log = tail(&self.log, 200),
        )
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.stop.send(());
            let _ = r.thread.join();
        }
        // The background service this profile started (and its sessions), never another's.
        let _ = std::process::Command::new(&self.cli.argv[0])
            .args(["daemon", "stop", "--any"])
            .env("CLAUDE_CONFIG_DIR", &self.config)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// How the rig is laid out.
pub struct Setup {
    /// The mini has its own clone of the repo (else it has none, and the origin is no GitHub
    /// project it could clone).
    pub mini_has_repo: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            mini_has_repo: true,
        }
    }
}

pub struct Rig {
    // Dropped in this order: the machines (agents, then Claude Code's services), the server,
    // the fake upstream, then the folder.
    pub laptop: Machine,
    pub mini: Machine,
    pub view: View,
    _server: Server,
    pub fake: FakeAnthropic,
    handover: Arc<Mutex<String>>,
    _tmp: tempfile::TempDir,
}

/// A started session: its id and folder.
pub struct Session {
    pub sid: String,
    pub folder: PathBuf,
}

impl Rig {
    pub async fn new(setup: Setup) -> Rig {
        let claude = claude_path().expect(
            "the move end-to-end tests need Claude Code (`claude`) on PATH; unset \
             POOLTIME_MOVE_E2E to skip them",
        );
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();

        let fake = FakeAnthropic::start().await;
        let handover = Arc::new(Mutex::new(HANDOVER.to_owned()));
        let h = handover.clone();
        fake.route("/v1/messages", move |r: &Recorded, _| {
            let body = r.json();
            let text = reply_text(&body, &h.lock().unwrap());
            answer(&text, body["stream"].as_bool().unwrap_or(false))
        });

        // The shared remote and the laptop's checkout of it.
        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        let laptop_repo = root.join("laptop/app");
        std::fs::create_dir_all(&laptop_repo).unwrap();
        git(&laptop_repo, &["init", "-q"]);
        write(&laptop_repo.join("README.md"), "hello\n");
        write(
            &laptop_repo.join(".gitignore"),
            ".claude/worktrees/\nnotes/\ntarget/\n",
        );
        git(&laptop_repo, &["add", "-A"]);
        git(&laptop_repo, &["commit", "-qm", "one"]);
        git(
            &laptop_repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&laptop_repo, &["push", "-qu", "origin", "main"]);
        let mini_repo = setup.mini_has_repo.then(|| {
            let r = root.join("mini-1/app");
            std::fs::create_dir_all(r.parent().unwrap()).unwrap();
            git(
                &root,
                &["clone", "-q", origin.to_str().unwrap(), r.to_str().unwrap()],
            );
            r
        });

        let dir = Arc::new(tempfile::tempdir_in(&root).unwrap());
        let settings = Settings {
            stale_after: Duration::from_secs(30),
            uploads: Some(UploadSettings::under(dir.path().join("uploads"))),
            moves_dir: Some(dir.path().to_path_buf()),
            move_timing: MoveTiming {
                tick: Duration::from_millis(200),
                resend: Duration::from_secs(1),
            },
            ..Settings::default()
        };
        let server = Server::start_with(dir, 0, settings);
        let laptop = machine(
            &server,
            &root,
            "laptop",
            Some(laptop_repo),
            MachineLocation::Local,
            &claude,
            &fake,
        )
        .await;
        let mini = machine(
            &server,
            &root,
            "mini-1",
            mini_repo,
            MachineLocation::Remote,
            &claude,
            &fake,
        )
        .await;
        let view = View::new(&server).await;
        let mut rig = Rig {
            laptop,
            mini,
            view,
            _server: server,
            fake,
            handover,
            _tmp: tmp,
        };
        rig.laptop.start();
        rig.mini.start();
        rig.wait(
            "both agents to report and take moves",
            SESSION_WAIT,
            async |r| {
                let snap = r.view.snapshot().await?;
                let ready = |n: &str| {
                    snap.machines.iter().any(|m| {
                        m.name == n && m.online && m.capabilities.iter().any(|c| c == "move")
                    })
                };
                (ready("laptop") && ready("mini-1")).then_some(())
            },
        )
        .await;
        rig
    }

    /// The handover the session gives from now on.
    pub fn set_handover(&self, text: &str) {
        *self.handover.lock().unwrap() = text.to_owned();
    }

    /// Poll `f` every 500 ms until it returns `Some`; past `timeout`, fail with both machines'
    /// state and logs.
    pub async fn wait<T>(
        &self,
        what: &str,
        timeout: Duration,
        mut f: impl AsyncFnMut(&Rig) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(v) = f(self).await {
                return v;
            }
            if Instant::now() >= deadline {
                self.fail(&format!("timed out after {timeout:?} waiting for {what}"))
                    .await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Fail the test with `why`, the server's moves and both machines' state and logs.
    pub async fn fail(&self, why: &str) -> ! {
        let moves = self
            .view
            .req("GET", "/fleet/v1/moves")
            .send()
            .await
            .ok()
            .map(|r| async { r.text().await.unwrap_or_default() });
        let moves = match moves {
            Some(f) => f.await,
            None => String::new(),
        };
        panic!(
            "{why}\n--- the server's moves\n{moves}\n{}{}",
            self.laptop.dump(),
            self.mini.dump()
        );
    }

    /// Start a real background session in `dir` on the laptop and wait until it answered and
    /// is idle, and the fleet lists it on the laptop.
    pub async fn start_session(&self, dir: &Path) -> Session {
        self.laptop.trust(dir);
        let d = match self.laptop.cli.dispatch(dir, "e2e", "say ok").await {
            Ok(d) => d,
            Err(e) => self.fail(&format!("claude --bg: {e:#}")).await,
        };
        let sid = d.session_id.clone();
        self.wait("the session to answer and wait", SESSION_WAIT, async |r| {
            let row = r.laptop.row(&sid)?;
            (row["status"] == "idle").then_some(())
        })
        .await;
        self.wait(
            "the fleet to list the session on the laptop",
            SESSION_WAIT,
            async |r| {
                let snap = r.view.snapshot().await?;
                snap.sessions
                    .iter()
                    .any(|s| s.machine == "laptop" && s.info.session_id == sid)
                    .then_some(())
            },
        )
        .await;
        Session {
            sid,
            folder: dir.to_path_buf(),
        }
    }

    /// The session's work in progress in its folder: a change to a tracked file, an untracked
    /// file, an ignored note, build output, and a durable schedule (so the move winds the
    /// session down first and waits for its handover).
    pub fn add_wip(&self, s: &Session) {
        let f = &s.folder;
        write(&f.join("README.md"), "hello, moved\n");
        write(&f.join("new.txt"), "untracked\n");
        write(&f.join("notes/plan.md"), "the plan\n");
        write(&f.join("target/out.bin"), "build output\n");
        write(
            &f.join(".claude/scheduled_tasks.json"),
            &json!({"tasks": [
                {"id": "c1", "cron": "0 9 * * *", "prompt": "standup", "createdBySessionId": s.sid,
                 "createdInProject": f, "recurring": true}
            ]})
            .to_string(),
        );
    }

    /// Ask the server to move the session (as `pooltime fleet move` does); the status code and
    /// answer.
    pub async fn ask_move(&self, sid: &str, to: &str) -> (u16, Value) {
        let r = self
            .view
            .req("POST", &format!("/fleet/v1/sessions/{sid}/move"))
            .json(&json!({"to": to}))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    /// [`Rig::ask_move`], which must be taken: the move's id.
    pub async fn start_move(&self, sid: &str, to: &str) -> String {
        let (code, out) = self.ask_move(sid, to).await;
        if code != 202 {
            self.fail(&format!("the move was not taken: {code} {out}"))
                .await;
        }
        out["move_id"].as_str().unwrap().to_owned()
    }

    /// The server's record of move `id`.
    pub async fn record(&self, id: &str) -> Option<Value> {
        let r = self
            .view
            .req("GET", &format!("/fleet/v1/moves/{id}"))
            .send()
            .await
            .ok()?;
        if !r.status().is_success() {
            return None;
        }
        r.json().await.ok()
    }

    /// Follow move `id` to its end; its record, which must be in `state`.
    pub async fn follow(&self, id: &str, state: &str) -> Value {
        let rec = self
            .wait(&format!("move {id} to end"), MOVE_WAIT, async |r| {
                let rec = r.record(id).await?;
                matches!(rec["state"].as_str(), Some("done" | "failed" | "aborted")).then_some(rec)
            })
            .await;
        if rec["state"] != state {
            self.fail(&format!(
                "move {id} ended {}, not {state}: {rec}",
                rec["state"]
            ))
            .await;
        }
        rec
    }

    /// Both machines' records of move `id` closed (the source's at its cleanup, the target's
    /// once the session runs there).
    pub async fn records_closed(&self, id: &str) {
        self.wait(
            "both machines to close their records of the move",
            SESSION_WAIT,
            async |r| {
                let a = r.laptop.record(id)?;
                let b = r.mini.record(id)?;
                (a["step"] == "done" && b["step"] == "done").then_some(())
            },
        )
        .await;
    }

    /// The session runs on `to` (per `claude agents` there: a row with a process) and is no
    /// longer listed on `from`; the folder it runs in on `to`.
    pub async fn runs_on(&self, sid: &str, to: &Machine, from: &Machine) -> PathBuf {
        let row = self
            .wait(
                &format!("the session running on {}", to.name),
                SESSION_WAIT,
                async |_| to.row(sid).filter(|r| r["pid"].is_number()),
            )
            .await;
        self.wait(
            &format!("the session gone from {}", from.name),
            SESSION_WAIT,
            async |_| from.row(sid).is_none().then_some(()),
        )
        .await;
        PathBuf::from(row["cwd"].as_str().unwrap_or_default())
    }

    /// The work in progress [`Rig::add_wip`] made is in `folder`; the build output is not.
    pub fn has_wip(&self, folder: &Path) {
        assert_eq!(
            read(&folder.join("README.md")),
            "hello, moved\n",
            "{}",
            folder.display()
        );
        assert_eq!(read(&folder.join("new.txt")), "untracked\n");
        assert_eq!(read(&folder.join("notes/plan.md")), "the plan\n");
        assert!(
            !folder.join("target/out.bin").exists(),
            "build output was carried to {}",
            folder.display()
        );
        // The change unstaged, as it was; the new file untracked.
        assert_eq!(git(folder, &["diff", "--name-only"]), "README.md");
        assert_eq!(git(folder, &["diff", "--cached", "--name-only"]), "");
        let untracked = git(folder, &["ls-files", "--others", "--exclude-standard"]);
        assert!(untracked.lines().any(|l| l == "new.txt"), "{untracked}");
    }

    /// The work in progress [`Rig::add_wip`] made is still in `folder`, build output too.
    pub fn has_wip_unmoved(&self, folder: &Path) {
        assert_eq!(read(&folder.join("README.md")), "hello, moved\n");
        assert_eq!(read(&folder.join("new.txt")), "untracked\n");
        assert_eq!(read(&folder.join("notes/plan.md")), "the plan\n");
        assert_eq!(read(&folder.join("target/out.bin")), "build output\n");
    }

    /// Whether the fake model was asked anything whose last message contains `text`.
    pub fn model_saw(&self, text: &str) -> bool {
        self.fake.requests_to("/v1/messages").iter().any(|r| {
            r.json()["messages"]
                .as_array()
                .and_then(|m| m.last())
                .is_some_and(|m| m.to_string().contains(text))
        })
    }
}

/// Join machine `name` to the server and configure its agent: real Claude Code in its own
/// temporary profile pointed at the fake upstream, its checkout as repo `app`, no shell (so the
/// files go as a pack through the server, not with rsync over fleet SSH), no peers, no updates
/// and no cleanup.
async fn machine(
    server: &Server,
    root: &Path,
    name: &str,
    repo: Option<PathBuf>,
    location: MachineLocation,
    claude: &Path,
    fake: &FakeAnthropic,
) -> Machine {
    let base = root.join(name);
    let config = base.join(PROFILE);
    let fleet = base.join("fleet");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&fleet).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"env": {
            "ANTHROPIC_BASE_URL": fake.url(),
            "ANTHROPIC_AUTH_TOKEN": "e2e",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "DISABLE_AUTOUPDATER": "1",
            "DISABLE_TELEMETRY": "1",
            "DISABLE_ERROR_REPORTING": "1"
        }})
        .to_string(),
    )
    .unwrap();
    // No folder trusted yet: the session's on the laptop is before it starts
    // ([`Machine::trust`]); on the target, the move trusts the folder it puts the session in.
    std::fs::write(
        config.join(".claude.json"),
        json!({"hasCompletedOnboarding": true, "projects": {}}).to_string(),
    )
    .unwrap();
    agent::join(&fleet, &server.code(Role::Machine, name))
        .await
        .unwrap();
    let mut cfg = AgentConfig::load(&fleet).unwrap();
    let argv = vec![claude.to_string_lossy().into_owned()];
    cfg.claude = argv.clone();
    cfg.claude_config_dir = Some(config.clone());
    cfg.ssh = Some(format!("x@{name}.local"));
    if let Some(r) = &repo {
        cfg.repos.insert("app".into(), r.to_string_lossy().into());
    }
    cfg.clone_root = Some(base.join("clones").to_string_lossy().into());
    cfg.location = Some(location);
    cfg.auto_update = false;
    cfg.cleanup.enabled = false;
    cfg.shell.enabled = false;
    cfg.peers.enabled = false;
    cfg.report_every = Duration::from_millis(300);
    cfg.save(&fleet).unwrap();
    let cfg = AgentConfig::load(&fleet).unwrap();
    let mut cli = ClaudeCli::new(argv);
    cli.config_dir = Some(config.clone());
    cli.env
        .insert("CLAUDE_CONFIG_DIR".into(), config.to_string_lossy().into());
    Machine {
        name: name.to_owned(),
        log: base.join("agent.log"),
        config,
        repo,
        fleet,
        cli,
        cfg,
        running: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wind_down_message_gets_the_handover_and_anything_else_ok() {
        let asked = json!({"messages": [
            {"role": "user", "content": "say ok"},
            {"role": "assistant", "content": [{"type": "text", "text": "ok"}]},
            {"role": "user", "content": [{"type": "text", "text": format!("{WIND_DOWN_START} Finish.")}]}
        ]});
        assert_eq!(reply_text(&asked, "H"), "H");
        // After it (the resume on the new machine), the history still holds it: "ok".
        let later = json!({"messages": [
            {"role": "user", "content": format!("{WIND_DOWN_START} Finish.")},
            {"role": "assistant", "content": [{"type": "text", "text": "H"}]},
            {"role": "user", "content": "Your handover was: H"}
        ]});
        assert_eq!(reply_text(&later, "H"), "ok");
        assert_eq!(reply_text(&json!({}), "H"), "ok");
        assert!(pooltime::fleet::agent::moves::source::WIND_DOWN.starts_with(WIND_DOWN_START));
    }
}
