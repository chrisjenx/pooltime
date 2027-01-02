//! The end-to-end move rig: a real fleet server, two real agents (`laptop`, local, and
//! `mini-1`, remote) each in a thread and runtime of its own, real Claude Code in a temporary
//! profile per machine, answered by the fake upstream, and real git (a bare "remote" and one
//! checkout of it per machine). Everything lives under one temporary folder.
//!
//! Safety:
//! - Each profile is `<tmp>/<machine>/.claude-e2e`, passed to every `claude` as
//!   `CLAUDE_CONFIG_DIR`; no real profile is named.
//! - Each agent's home folder is `<tmp>/<machine>/home`: every thread of its runtime answers it
//!   for [`pooltime::config::home_dir`], so what a move reads or writes under the home folder
//!   (Deploy's login) is the temporary one. Pooltime's own state
//!   lives in the rig's temporary fleet folder; `Paths::resolve` still reads the real `HOME`,
//!   but nothing a move does writes there. The
//!   processes the agents and the rig run (`claude`, `git`) keep the real `HOME`, as
//!   `claude_compat` does: on macOS the user's keychain is found through it, and a temporary
//!   `HOME` can make macOS ask to create one. Claude Code's own files go to the temporary
//!   profile, and it signs in with the token in the profile's settings. Every finished move is checked to have
//!   restored no env keys and written nothing into either home.
//! - Every `claude` call of the rig's own runs off the async workers and is killed after
//!   [`CLAUDE_TIMEOUT`]; every wait is bounded and fails with a dump of both machines.
//! - Each profile's Claude Code background service is stopped when the rig is dropped, also when
//!   a test fails.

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
pub const WIND_DOWN_START: &str = "This session is about to move to another machine.";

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
pub fn answer(text: &str, stream: bool) -> Reply {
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

/// An answer that calls the tool `name` with `input`, streamed or not as asked.
pub fn tool_call(id: &str, name: &str, input: &Value, stream: bool) -> Reply {
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    if !stream {
        return Reply::json(
            200,
            &json!({"id": format!("msg_{id}"), "type": "message", "role": "assistant",
                    "model": "claude", "content": [
                        {"type": "tool_use", "id": id, "name": name, "input": input}],
                    "stop_reason": "tool_use", "usage": usage}),
        );
    }
    Reply::sse(vec![
        event(
            "message_start",
            json!({"type": "message_start", "message": {"id": format!("msg_{id}"),
                   "type": "message", "role": "assistant", "model": "claude", "content": [],
                   "usage": usage}}),
        ),
        event(
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
                   "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
        ),
        event(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
                   "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
        ),
        event(
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        event(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"},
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

/// A transcript's rows (a line still being written is left out).
fn rows(transcript: &str) -> impl Iterator<Item = Value> + '_ {
    transcript
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
}

/// What a session was told, from its transcript: its user messages, and the rows Claude Code
/// writes when one is queued or leaves the queue. Claude Code's other rows, some of them written
/// after a turn, are left out.
pub fn told(transcript: &str) -> Vec<Value> {
    rows(transcript)
        .filter(|r| r["type"] == "user" || r["type"] == "queue-operation")
        .collect()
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

/// How long one `claude` call of the rig's own may take (as the agent's `CLI_TIMEOUT`); it is
/// killed after it.
const CLAUDE_TIMEOUT: Duration = Duration::from_secs(20);

/// Run `claude args` in profile `config` (blocking), killed after `timeout`: its stdout, or why
/// it failed (it could not run, it failed, or it took too long).
fn claude_blocking(
    claude: &Path,
    config: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    use std::io::Read;
    let shown = format!("claude {}", args.join(" "));
    let mut child = std::process::Command::new(claude)
        .args(args)
        .env("CLAUDE_CONFIG_DIR", config)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{shown}: {e}"))?;
    // Read while it runs, so a full pipe never holds it up.
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = out.read_to_end(&mut s);
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = err.read_to_end(&mut s);
        s
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{shown} took longer than {timeout:?} and was killed"
                ));
            }
            Err(e) => return Err(format!("{shown}: {e}")),
        }
    };
    let stdout = reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "{shown} failed ({status}): {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// A running agent: its own thread and runtime, as in a process of its own; its log lines go
/// to its own file.
struct Running {
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

/// Run the agent for `cfg` on its own thread and runtime. Every thread of that runtime (the
/// blocking ones too) logs to `log` and takes `home` as the home folder
/// ([`pooltime::config::set_thread_home`]): what the agent derives from the home folder (a move's
/// dependencies, their restore, Deploy's login, `~/.claude.json`) is the machine's own temporary
/// one. The processes it runs (`claude`, `git`) keep the real `HOME`.
fn launch(cfg: AgentConfig, cli: ClaudeCli, log: &Path, home: &Path) -> Running {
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
    let home = home.to_path_buf();
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _guard = tracing::dispatcher::set_default(&dispatch);
        pooltime::config::set_thread_home(Some(home.clone()));
        let on_start = dispatch.clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .on_thread_start(move || {
                std::mem::forget(tracing::dispatcher::set_default(&on_start));
                pooltime::config::set_thread_home(Some(home.clone()));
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

/// One machine: its folder, temporary home, Claude Code profile, checkout (unless it has none),
/// fleet folder, agent and log.
pub struct Machine {
    pub name: String,
    /// The agent's home folder (empty but for what a move writes there).
    pub home: PathBuf,
    /// Its Claude Code profile (`CLAUDE_CONFIG_DIR`).
    pub config: PathBuf,
    /// Its checkout of the repo `app`, when it has one.
    pub repo: Option<PathBuf>,
    pub fleet: PathBuf,
    pub log: PathBuf,
    pub cli: ClaudeCli,
    pub cfg: AgentConfig,
    running: Option<Running>,
}

impl Machine {
    pub fn repo(&self) -> &Path {
        self.repo.as_deref().expect("this machine has the repo")
    }

    /// Start the agent (it must not be running).
    pub fn start(&mut self) {
        assert!(self.running.is_none());
        self.running = Some(launch(
            self.cfg.clone(),
            self.cli.clone(),
            &self.log,
            &self.home,
        ));
    }

    /// Views may allow or deny the permission prompts of its sessions, from the agent's next start on.
    pub fn answers_prompts(&mut self) {
        let file = AgentConfig::path(&self.fleet);
        write(&file, &(read(&file) + "\n[prompts]\nanswers = true\n"));
        self.cfg = AgentConfig::load(&self.fleet).unwrap();
        assert!(self.cfg.prompts.answers);
    }

    /// Its sessions are told messages from the agent's next start on, in a profile as `pooltime agent
    /// setup` leaves it.
    fn takes_messages(&mut self) {
        self.cfg.peers.enabled = true;
        let file = self.config.join("settings.json");
        let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
        v["crossSessionInbound"] = json!("accept");
        write(&file, &v.to_string());
    }

    /// Stop the agent and wait until it is gone.
    pub fn stop(&mut self) {
        let r = self.running.take().expect("the agent runs");
        let _ = r.stop.send(());
        tokio::task::block_in_place(|| r.thread.join()).unwrap();
    }

    /// As a power cut does to it: every process of its Claude Code (its service, the sessions, what they
    /// run) ends at once and cleans nothing up. `politely`: they are asked to end first, as in a
    /// shutdown. Only processes that this profile's folder is named to, and their children.
    pub fn power_cut(&self, politely: bool) {
        let signal = |sig: i32| {
            for pid in self.processes() {
                // SAFETY: a plain kill(2) of a process found just now by this profile's own path.
                unsafe { libc::kill(pid, sig) };
            }
        };
        let gone = |within: Duration| {
            let until = Instant::now() + within;
            while !self.processes().is_empty() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        if politely {
            signal(libc::SIGTERM);
            gone(Duration::from_secs(5));
        }
        let until = Instant::now() + Duration::from_secs(20);
        while !self.processes().is_empty() {
            assert!(Instant::now() < until, "{}: something lives on", self.name);
            signal(libc::SIGKILL);
            gone(Duration::from_secs(1));
        }
    }

    /// The process of the session `sid`, once it has one.
    fn process_of(&self, sid: &str) -> Option<i32> {
        let all = std::fs::read_dir(self.config.join("sessions")).ok()?;
        all.flatten().find_map(|e| {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok()?;
            // Never 0 or less, which would be more than one process to a `kill`.
            let pid = i32::try_from(v["pid"].as_i64()?).ok().filter(|p| *p > 1)?;
            (v["sessionId"] == sid).then_some(pid)
        })
    }

    /// End the next process of the session `sid` as soon as it is there: a crash, mostly before it has read
    /// what it was started with. A whole move may come before that process.
    pub fn crash_next(&self, sid: &str) {
        let until = Instant::now() + MOVE_WAIT;
        loop {
            if let Some(pid) = self.process_of(sid) {
                // SAFETY: a plain kill(2) of the process that this profile's own file names.
                unsafe { libc::kill(pid, libc::SIGKILL) };
                return;
            }
            assert!(Instant::now() < until, "{}: no process", self.name);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The processes that run with this profile as their `CLAUDE_CONFIG_DIR`, and all under them.
    fn processes(&self) -> Vec<i32> {
        let mark = format!("CLAUDE_CONFIG_DIR={}", self.config.display());
        // `(pid, parent, whether it has the mark)`.
        let all: Vec<(i32, i32, bool)> = if cfg!(target_os = "macos") {
            let out = std::process::Command::new("ps")
                .args(["eww", "-axo", "pid=,ppid=,command="])
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let row = |l: &str| {
                let (pid, rest) = l.trim_start().split_once(' ')?;
                let (ppid, what) = rest.trim_start().split_once(' ')?;
                Some((pid.parse().ok()?, ppid.parse().ok()?, what.contains(&mark)))
            };
            text.lines().filter_map(row).collect()
        } else {
            let row = |e: std::fs::DirEntry| {
                let pid = e.file_name().to_str()?.parse().ok()?;
                let stat = std::fs::read_to_string(e.path().join("stat")).ok()?;
                // After the name, which may hold anything: the state, then the parent.
                let mut rest = stat.rsplit_once(')')?.1.split_whitespace();
                if rest.next()? == "Z" {
                    return None;
                }
                let ppid = rest.next()?.parse().ok()?;
                let env = std::fs::read(e.path().join("environ")).unwrap_or_default();
                let env = String::from_utf8_lossy(&env).into_owned();
                Some((pid, ppid, env.contains(&mark)))
            };
            let procs = std::fs::read_dir("/proc").into_iter().flatten().flatten();
            procs.filter_map(row).collect()
        };
        let me = std::process::id() as i32;
        let mut mine: Vec<i32> = (all.iter())
            .filter(|(pid, _, marked)| *marked && *pid != me)
            .map(|(pid, ..)| *pid)
            .collect();
        loop {
            let more: Vec<i32> = (all.iter())
                .filter(|(pid, ppid, _)| mine.contains(ppid) && !mine.contains(pid) && *pid != me)
                .map(|(pid, ..)| *pid)
                .collect();
            if more.is_empty() {
                return mine;
            }
            mine.extend(more);
        }
    }

    /// `claude agents --json --all` in this profile, parsed; off the async workers, killed
    /// after [`CLAUDE_TIMEOUT`].
    pub async fn agents(&self) -> Result<Vec<Value>, String> {
        let (claude, config) = (PathBuf::from(&self.cli.argv[0]), self.config.clone());
        let out = tokio::task::spawn_blocking(move || {
            claude_blocking(
                &claude,
                &config,
                &["agents", "--json", "--all"],
                CLAUDE_TIMEOUT,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        serde_json::from_str(&out).map_err(|e| format!("claude agents --json: {e}"))
    }

    /// The session's row in `claude agents` here: `Err` when the listing failed.
    pub async fn row(&self, sid: &str) -> Result<Option<Value>, String> {
        Ok(self.agents().await?.into_iter().find(|r| {
            r["sessionId"] == sid || r["id"].as_str().is_some_and(|j| sid.starts_with(j))
        }))
    }

    /// Trust `dir` in this profile, as accepting Claude Code's trust prompt there does (it
    /// looks at the exact folder, not its parents). A Claude Code of this profile may be saving
    /// the same file (a session that is ending does): it holds this lock from its read to its
    /// write, and a write of ours in between would be lost.
    pub fn trust(&self, dir: &Path) {
        let file = self.config.join(".claude.json");
        let lock = self.config.join(".claude.json.lock");
        let until = Instant::now() + CLAUDE_TIMEOUT;
        while let Err(e) = std::fs::create_dir(&lock) {
            assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists, "{e}");
            assert!(Instant::now() < until, "{}: still locked", file.display());
            // One of a process that was killed: Claude Code takes it over after 10 s too.
            let age = std::fs::metadata(&lock).and_then(|m| m.modified());
            if age.is_ok_and(|t| t.elapsed().is_ok_and(|d| d > Duration::from_secs(10))) {
                let _ = std::fs::remove_dir(&lock);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let trusted = pooltime::fleet::agent::trust::trust(&file, dir);
        std::fs::remove_dir(&lock).unwrap();
        trusted.unwrap();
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

    /// The session's job file (`jobs/<id>/state.json`), or null.
    pub fn job(&self, sid: &str) -> Value {
        let file = self.config.join(format!("jobs/{}/state.json", &sid[..8]));
        std::fs::read_to_string(file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null)
    }

    async fn dump(&self) -> String {
        let records: Vec<String> = std::fs::read_dir(self.fleet.join("moves"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .map(|e| format!("{}: {}", e.file_name().to_string_lossy(), read(&e.path())))
            .collect();
        let agents = match self.agents().await {
            Ok(rows) => serde_json::to_string_pretty(&rows).unwrap_or_default(),
            Err(e) => format!("(not listed: {e})"),
        };
        format!(
            "--- {name}: claude agents\n{agents}\n--- {name}: its sessions\n{jobs}\n--- {name}: \
             move records\n{records}\n--- {name}: Claude Code's service\n{service}\n--- {name}: \
             agent log (last 200 lines)\n{log}\n",
            name = self.name,
            jobs = self.jobs().join("\n"),
            records = records.join("\n"),
            service = tail(&self.config.join("daemon.log"), 60),
            log = tail(&self.log, 200),
        )
    }

    /// What Claude Code's file says of each job, and how its conversation ends.
    fn jobs(&self) -> Vec<String> {
        let jobs = std::fs::read_dir(self.config.join("jobs"));
        let jobs = jobs.into_iter().flatten().flatten();
        let of = |e: std::fs::DirEntry| {
            let file = std::fs::read_to_string(e.path().join("state.json")).ok()?;
            let v: Value = serde_json::from_str(&file).ok()?;
            let keys = ["state", "tempo", "needs", "inFlight", "fan", "queuedPrompt"];
            let says: Vec<String> = (keys.iter())
                .filter(|k| !v[**k].is_null())
                .map(|k| format!("{k}: {}", v[*k]))
                .collect();
            let flags = v["respawnFlags"].as_array().into_iter().flatten();
            // Their names alone: a value can be long.
            let flags: Vec<&str> = flags
                .filter_map(|f| f.as_str()?.split('=').next())
                .collect();
            let said = v["resumeSessionId"].as_str().or(v["sessionId"].as_str());
            let said = said.and_then(|s| self.transcript(s));
            let said = said.and_then(|t| std::fs::read_to_string(t).ok());
            let said: Vec<String> = rows(said.as_deref().unwrap_or_default())
                .filter(|r| r["timestamp"].is_string())
                .map(|r| {
                    let text = match &r["type"] {
                        t if t == "attachment" => r["attachment"].to_string(),
                        _ => format!("{}{}{}", r["operation"], r["content"], r["message"]),
                    };
                    let cut: String = text.chars().take(300).collect();
                    format!("  {} {} {cut}", r["timestamp"], r["type"])
                })
                .collect();
            let end = said[said.len().saturating_sub(14)..].join("\n");
            let name = e.file_name().to_string_lossy().into_owned();
            Some(format!("{name}: {} {flags:?}\n{end}", says.join(", ")))
        };
        jobs.filter_map(of).collect()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.stop.send(());
            let _ = r.thread.join();
        }
        // The background service this profile started (and its sessions), never another's;
        // killed if it hangs.
        if let Err(e) = claude_blocking(
            Path::new(&self.cli.argv[0]),
            &self.config,
            &["daemon", "stop", "--any"],
            Duration::from_secs(30),
        ) {
            eprintln!("{}: stopping Claude Code's service: {e}", self.name);
        }
    }
}

/// How the rig is laid out.
pub struct Setup {
    /// The mini has its own clone of the repo (else it has none, and the origin is no GitHub
    /// project it could clone).
    pub mini_has_repo: bool,
    /// The laptop takes messages for its sessions, and the server keeps assistants' lists.
    pub messages: bool,
    /// The mini takes them too, its checkout is one of `acme/shop`, and this build is its `pooltime`:
    /// an assistant can be set up there.
    pub assistant: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            mini_has_repo: true,
            messages: false,
            assistant: false,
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
        let db = dir.path().join("fleet.db");
        let settings = Settings {
            fleet_db: setup.messages.then_some(db),
            lists: setup.messages.then(Default::default),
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
        let mut laptop = machine(
            &server,
            &root,
            "laptop",
            Some(laptop_repo),
            MachineLocation::Local,
            &claude,
            &fake,
        )
        .await;
        let mut mini = machine(
            &server,
            &root,
            "mini-1",
            mini_repo,
            MachineLocation::Remote,
            &claude,
            &fake,
        )
        .await;
        if setup.messages {
            let exe = env!("CARGO_BIN_EXE_pooltime").into();
            agent::peers::ProcessSpawner::run_with(exe);
            laptop.takes_messages();
            if setup.assistant {
                mini.takes_messages();
                let repo = mini.repo().to_path_buf();
                let shop = "https://github.com/acme/shop.git";
                git(&repo, &["remote", "set-url", "origin", shop]);
                mini.trust(&repo);
                // Claude Code trusts the server too, whose certificate is its own.
                let file = mini.config.join("settings.json");
                let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
                v["env"]["NODE_EXTRA_CA_CERTS"] = json!(mini.cfg.cert);
                v["env"]["ENABLE_TOOL_SEARCH"] = json!("false");
                write(&file, &v.to_string());
                let bin = mini.home.join(".local/bin");
                std::fs::create_dir_all(&bin).unwrap();
                let exe = env!("CARGO_BIN_EXE_pooltime");
                std::os::unix::fs::symlink(exe, bin.join("pooltime")).unwrap();
            }
            pooltime::fleet::server::lists::spawn(&server.state);
            pooltime::fleet::server::notices::spawn(&server.state);
        }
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

    /// The server's lists.
    pub fn lists(&self) -> Arc<pooltime::fleet::server::lists::ListStore> {
        self._server.state.lists.clone().unwrap()
    }

    /// What the fleet's MCP server says to `call` from a session on the laptop.
    pub async fn mcp(&self, call: &Value) -> Value {
        self.mcp_from("", call).await
    }

    /// The same, from the session `from`.
    pub async fn mcp_from(&self, from: &str, call: &Value) -> Value {
        let path = format!("/fleet/v1/fleet-mcp/{}", &PROFILE[1..]);
        let mut r = self.view.req_as(&self.laptop.cfg.token, "POST", &path);
        if !from.is_empty() {
            r = r.header(pooltime::fleet::proto::SESSION_HEADER, from);
        }
        r.json(call).send().await.unwrap().json().await.unwrap()
    }

    /// The handover the session gives now.
    pub fn handover(&self) -> String {
        self.handover.lock().unwrap().clone()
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
        let asked: Vec<String> = self
            .fake
            .requests_to("/v1/messages")
            .iter()
            .rev()
            .take(6)
            .map(|r| {
                let last = r.json()["messages"]
                    .as_array()
                    .and_then(|m| m.last())
                    .map(|m| m["content"].to_string())
                    .unwrap_or_default();
                let cut: String = last.chars().take(600).collect();
                format!("{:?}: {cut}", r.header("authorization"))
            })
            .collect();
        let known = self.view.snapshot().await.map(|s| s.sessions);
        let known: Vec<String> = (known.iter().flatten())
            .map(|s| {
                let (i, on) = (&s.info, &s.machine);
                let (id, state) = (&i.session_id, &i.state);
                format!("{id} on {on}: {state:?}, read-only {}", i.read_only)
            })
            .collect();
        let known = known.join("\n");
        panic!(
            "{why}\n--- the sessions as the server knows them\n{known}\n--- the model's last requests (newest first)\n{}\n--- the server's moves\n{moves}\n{}{}",
            asked.join("\n"),
            self.laptop.dump().await,
            self.mini.dump().await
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
        // "idle" alone doesn't say that it answered: the row can say so before the answer is in
        // the transcript.
        self.wait(
            "the session's answer in its transcript",
            SESSION_WAIT,
            async |r| {
                let t = std::fs::read_to_string(r.laptop.transcript(&sid)?).ok()?;
                let answered = rows(&t).any(|r| r["type"] == "assistant");
                answered.then_some(())
            },
        )
        .await;
        self.wait("the session to answer and wait", SESSION_WAIT, async |r| {
            let row = r.laptop.row(&sid).await.ok()??;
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
        self.nothing_outside(id).await;
    }

    /// Move `id` touched nothing outside the checkout and the conversation: neither machine's
    /// record says it restored a key (no test has an env file), and neither temporary home was
    /// written to.
    pub async fn nothing_outside(&self, id: &str) {
        for m in [&self.laptop, &self.mini] {
            let Some(rec) = m.record(id) else { continue };
            if !rec["deps_written"].is_null() {
                self.fail(&format!("move {id} restored keys on {}: {rec}", m.name))
                    .await;
            }
            let written: Vec<String> = std::fs::read_dir(&m.home)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            if !written.is_empty() {
                self.fail(&format!(
                    "move {id} wrote into {}'s home folder: {written:?}",
                    m.name
                ))
                .await;
            }
        }
    }

    /// The session runs on `to` (per `claude agents` there: a row with a process) and is no
    /// longer listed on `from`; the folder it runs in on `to`.
    pub async fn runs_on(&self, sid: &str, to: &Machine, from: &Machine) -> PathBuf {
        let folder = self.runs_there(sid, to).await;
        self.wait(
            &format!("the session gone from {}", from.name),
            SESSION_WAIT,
            async |_| from.row(sid).await.ok()?.is_none().then_some(()),
        )
        .await;
        folder
    }

    /// The session runs on `to` (a row with a process there); the folder it runs in. The old
    /// machine may still list it (a kept copy).
    pub async fn runs_there(&self, sid: &str, to: &Machine) -> PathBuf {
        let row = self
            .wait(
                &format!("the session running on {}", to.name),
                SESSION_WAIT,
                async |_| {
                    to.row(sid)
                        .await
                        .ok()
                        .flatten()
                        .filter(|r| r["pid"].is_number())
                },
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

    /// How many requests the fake model has had so far (to look only at later ones).
    pub fn asked_so_far(&self) -> usize {
        self.fake.requests_to("/v1/messages").len()
    }

    /// Whether `on`'s profile asked the model with a request whose messages hold all of `texts`.
    pub fn asked_with(&self, on: &str, texts: &[&str]) -> bool {
        let token = format!("Bearer e2e-{on}");
        self.fake
            .requests_to("/v1/messages")
            .iter()
            .filter(|r| r.header("authorization") == Some(token.as_str()))
            .any(|r| {
                let said = r.json()["messages"].to_string();
                texts.iter().all(|t| said.contains(t))
            })
    }

    /// Whether, after the first `since` requests, `to`'s profile asked the model with the
    /// resume's own message among the user's: moved from `from` to `to`, with `handover`.
    /// (Claude Code may add its own user message after it, such as an environment update for
    /// the new folder.)
    pub fn resumed_with(&self, since: usize, from: &str, to: &str, handover: &str) -> bool {
        let token = format!("Bearer e2e-{to}");
        let moved = format!("[pooltime] This session moved from {from} to {to}.");
        let carried = format!("Your handover was: {handover}");
        self.fake
            .requests_to("/v1/messages")
            .iter()
            .skip(since)
            .filter(|r| r.header("authorization") == Some(token.as_str()))
            .any(|r| {
                let body = r.json();
                body["messages"].as_array().into_iter().flatten().any(|m| {
                    let text = m["content"].to_string();
                    m["role"] == "user" && text.contains(&moved) && text.contains(&carried)
                })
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
    let home = base.join("home");
    let config = base.join(PROFILE);
    let fleet = base.join("fleet");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&fleet).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"env": {
            "ANTHROPIC_BASE_URL": fake.url(),
            // Each profile's own, so the fake model's requests say which machine asked.
            "ANTHROPIC_AUTH_TOKEN": format!("e2e-{name}"),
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
        home,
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
    fn only_messages_count_as_told() {
        let asked = r#"{"type":"user","message":{"role":"user","content":"say ok"}}"#;
        // What Claude Code wrote after the transcript was first read, in a run of CI.
        let later = r#"{"type":"last-prompt","lastPrompt":"say ok"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}}
{"type":"system","subtype":"turn_duration","durationMs":658}"#;
        let before = told(asked);
        assert_eq!(before.len(), 1);
        assert_eq!(told(&format!("{asked}\n{later}\n")), before);
        for more in [
            r#"{"type":"user","message":{"role":"user","content":"You are about to move"}}"#,
            r#"{"type":"queue-operation","operation":"enqueue","content":"You are about to move"}"#,
        ] {
            assert_ne!(told(&format!("{asked}\n{later}\n{more}\n")), before);
        }
    }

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
