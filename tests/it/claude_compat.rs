//! Real Claude Code against what fleet mode depends on, answered by the fake upstream so no model
//! is called: the internals the agent reads (`claude agents --json`, a `--bg` session's
//! `state.json`, stop and remove), `←` leaving `claude attach` through the view's relay, the parts
//! of `claude agents` the view mirrors, and Claude Code's own slash commands (`cc_commands.json`).
//! Runs only with `POOLTIME_CLAUDE_COMPAT=1` (the compat CI job): it needs `claude` on `PATH` and
//! starts Claude Code's background supervisor for a temporary config dir.
//! `POOLTIME_COMPAT_DUMP=1` prints each screen it reads; `POOLTIME_CC_COMMANDS_OUT=FILE` writes
//! the slash commands it found as a new `cc_commands.json`.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pooltime::fleet::view::relay::{self, End};

use pooltime::fleet::claude::actions::{Dispatched, REPLY_QUEUED};
use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::proto::SessionStatus;
use serde_json::json;

use crate::support::fake_anthropic::{FakeAnthropic, Reply};

mod idle;

fn event(name: &str, data: serde_json::Value) -> (Duration, String) {
    (Duration::ZERO, format!("event: {name}\ndata: {data}\n\n"))
}

/// A one-word answer, streamed or not as asked.
fn answer(stream: bool) -> Reply {
    let usage = json!({"input_tokens": 1, "output_tokens": 1});
    if !stream {
        return Reply::json(
            200,
            &json!({"id": "msg_c", "type": "message", "role": "assistant", "model": "claude",
                    "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
                    "usage": usage}),
        );
    }
    Reply::sse(vec![
        event(
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_c", "type": "message",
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
                   "delta": {"type": "text_delta", "text": "ok"}}),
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

async fn until<T>(what: &str, f: impl AsyncFnMut() -> Option<T>) -> T {
    crate::support::until(what, Duration::from_secs(90), Duration::from_millis(500), f).await
}

/// Stops the background supervisor the config dir started, also when an assertion fails.
struct StopSupervisor(PathBuf);

impl Drop for StopSupervisor {
    fn drop(&mut self) {
        let _ = std::process::Command::new("claude")
            .args(["daemon", "stop", "--any"])
            .env("CLAUDE_CONFIG_DIR", &self.0)
            .status();
    }
}

/// A new profile in `dir` whose Claude Code talks to `fake`.
fn profile(dir: &Path, fake: &FakeAnthropic) -> (PathBuf, ClaudeCli, StopSupervisor) {
    let config = dir.join("claude");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"env": {"ANTHROPIC_BASE_URL": fake.url(), "ANTHROPIC_AUTH_TOKEN": "compat"}})
            .to_string(),
    )
    .unwrap();
    let mut cli = ClaudeCli::new(vec!["claude".into()]);
    cli.config_dir = Some(config.clone());
    cli.env
        .insert("CLAUDE_CONFIG_DIR".into(), config.to_string_lossy().into());
    let supervisor = StopSupervisor(config.clone());
    (config, cli, supervisor)
}

/// A new git repository `name` in `dir`.
fn repo_in(dir: &Path, name: &str) -> PathBuf {
    let repo = dir.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status();
    assert!(init.unwrap().success());
    repo.canonicalize().unwrap()
}

fn trust(config: &Path, repos: &[&PathBuf]) {
    let trusted = |r: &&PathBuf| {
        let r = r.to_string_lossy().into_owned();
        (r, json!({"hasTrustDialogAccepted": true}))
    };
    let projects: serde_json::Map<_, _> = repos.iter().map(trusted).collect();
    std::fs::write(
        config.join(".claude.json"),
        json!({"hasCompletedOnboarding": true, "projects": projects}).to_string(),
    )
    .unwrap();
}

#[tokio::test]
async fn real_claude_code_matches_what_the_agent_reads() {
    if std::env::var_os("POOLTIME_CLAUDE_COMPAT").is_none() {
        return;
    }
    let fake = FakeAnthropic::start().await;
    fake.route("/v1/messages", |r, _| {
        answer(r.json()["stream"].as_bool().unwrap_or(false))
    });
    let dir = tempfile::tempdir().unwrap();
    let (config, cli, _supervisor) = profile(dir.path(), &fake);
    let (repo, mcp_repo) = (repo_in(dir.path(), "repo"), repo_in(dir.path(), "mcp-repo"));
    trust(&config, &[&repo, &mcp_repo]);

    assert!(cli.list().await.expect("claude agents --json").is_empty());
    let d = cli
        .dispatch(&repo, "compat", "say ok")
        .await
        .expect("claude --bg");
    let row = until("the session in claude agents --json", async || {
        cli.list()
            .await
            .ok()?
            .into_iter()
            .find(|s| s.session_id == d.session_id)
    })
    .await;
    assert!(!row.degraded, "state.json no longer parses: {row:?}");
    // The turn reaches the gateway and ends; state.json carries the answer and the idle status.
    let row = until("the session to answer and wait", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter().find(|s| {
            s.session_id == d.session_id
                && s.status == Some(SessionStatus::Idle)
                && s.detail.as_deref() == Some("ok")
        })
    })
    .await;
    assert!(!row.degraded, "state.json no longer parses: {row:?}");
    assert!(row.created_at.is_some(), "no createdAt: {row:?}");
    // A default colour (pooltime's `[colors]`) is written where `/color` keeps it; the session
    // keeps it through a stop, a restart and a turn, and agent view tints the name with it.
    assert!(
        pooltime::fleet::claude::jobfiles::set_color_if_unset(&config, &d.job_id, "green")
            .expect("set the colour")
    );
    let auth = fake.requests_to("/v1/messages")[0]
        .header("authorization")
        .map(str::to_owned);
    assert_eq!(
        auth.as_deref(),
        Some("Bearer compat"),
        "the gateway env was not used"
    );
    // A quick reply to a stopped session restarts it with the reply as its next prompt.
    cli.stop_session(&d.session_id).await.expect("stop");
    until("the session to stop", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter()
            .find(|s| s.session_id == d.session_id && s.status != Some(SessionStatus::Idle))
    })
    .await;
    let asked = fake.requests_to("/v1/messages").len();
    let t0 = Instant::now();
    cli.reply_session(&d.session_id, "say ok again")
        .await
        .expect("reply to a stopped session");
    until("the stopped session to answer the reply", async || {
        let answered = fake
            .requests_to("/v1/messages")
            .iter()
            .skip(asked)
            .any(|r| r.json()["messages"].to_string().contains("say ok again"));
        answered.then_some(())
    })
    .await;
    eprintln!("reply woke a stopped session in {:?}", t0.elapsed());
    let row = until("the answered reply's row", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter()
            .find(|s| s.session_id == d.session_id && s.status == Some(SessionStatus::Idle))
    })
    .await;
    assert_eq!(
        row.color.as_deref(),
        Some("green"),
        "the session dropped the colour pooltime set: {row:?}"
    );

    let mcp = json!({"mcpServers": {"probe": {"type": "http",
                                              "url": format!("{}/mcp", fake.url())}}});
    a_new_project_mcp_server_blocks_no_session(&cli, &config, &mcp_repo, &mcp).await;
    respawns_an_idle_session(&cli, &config, &d.session_id).await;
    attach_leaves_on_left_arrow(&config, &repo, &d.job_id);
    a_session_whose_worktree_is_gone_opens_in_its_project(&cli, &config, &repo).await;
    agent_view_shows_what_the_view_mirrors(&config, &repo);
    slash_commands_match_cc_commands_json(&config, &repo);

    cli.stop_session(&d.session_id).await.expect("stop");
    cli.remove_session(&d.session_id).await.expect("remove");
    until("the session to go", async || {
        let rows = cli.list().await.ok()?;
        (!rows.iter().any(|s| s.session_id == d.session_id)).then_some(())
    })
    .await;
}

/// A server nobody approved in a repo's `.mcp.json`, which Claude Code would hold a session on
/// ("New MCP server found in this project") before it reads its prompt: neither a session started
/// by hand before the server was added, when the agent restarts it, nor one the agent starts.
async fn a_new_project_mcp_server_blocks_no_session(
    cli: &ClaudeCli,
    config: &Path,
    repo: &Path,
    mcp: &serde_json::Value,
) {
    let idle = |sid: String, not: Option<u32>| async move {
        until("the session in a repo with an MCP server", async || {
            let rows = cli.list().await.ok()?;
            rows.into_iter().find(|s| {
                s.session_id == sid
                    && s.status == Some(SessionStatus::Idle)
                    && s.detail.as_deref() == Some("ok")
                    && s.pid.is_some()
                    && s.pid != not
            })
        })
        .await
    };
    let out = std::process::Command::new("claude")
        .args(["--bg", "--name=by-hand", "--", "say ok"])
        .env("CLAUDE_CONFIG_DIR", config)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let by_hand = until("the session started by hand", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter().find(|s| s.name == "by-hand")
    })
    .await
    .session_id;
    let before = idle(by_hand.clone(), None).await;
    std::fs::write(repo.join(".mcp.json"), mcp.to_string()).unwrap();
    until("the restart", async || {
        (cli.respawn_session(&by_hand).await.expect("respawn") == "applied").then_some(())
    })
    .await;
    idle(by_hand.clone(), before.pid).await;

    let d = cli
        .dispatch(repo, "mcp", "say ok")
        .await
        .expect("claude --bg");
    idle(d.session_id.clone(), None).await;
    for sid in [&by_hand, &d.session_id] {
        cli.stop_session(sid).await.expect("stop");
        cli.remove_session(sid).await.expect("remove");
    }
}

/// Claude Code doesn't start a session again whose folder is gone, and does once its job names the
/// project's folder: same session, same conversation.
async fn a_session_whose_worktree_is_gone_opens_in_its_project(
    cli: &ClaudeCli,
    config: &Path,
    repo: &Path,
) {
    use pooltime::fleet::claude::jobfiles::leave_gone_folder;
    let d = asleep_without_its_worktree(cli, repo, "gone", "say ok in a worktree").await;

    let mut refused = Term::start(config, repo, &["attach", &d.job_id]);
    match refused.ended(60) {
        Some(End::Exited(said)) => assert!(said.contains(&d.job_id), "cut short: {said}"),
        end => panic!("Claude Code starts it without its folder now: {end:?}"),
    }
    let to = leave_gone_folder(config, &d.job_id).expect("the job's new folder");
    assert_eq!(to.as_deref(), Some(repo));
    let t = Term::start(config, repo, &["attach", &d.job_id]);
    t.wait("its conversation, and a prompt", 60, |s| {
        s.contents().contains("say ok in a worktree") && relay::prompt_is_empty(s)
    });
    t.close();
    cli.stop_session(&d.session_id).await.expect("stop");
    cli.remove_session(&d.session_id).await.expect("remove");
}

/// A session in the worktree `name` of `repo` that answered `first`.
async fn answered_in_a_worktree(
    cli: &ClaudeCli,
    repo: &Path,
    name: &str,
    first: &str,
) -> Dispatched {
    let tree = repo.join(".claude/worktrees").join(name);
    std::fs::create_dir_all(&tree).unwrap();
    let d = cli.dispatch(&tree, name, first).await.expect("claude --bg");
    until("the session in the worktree to answer", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter()
            .find(|s| s.session_id == d.session_id && s.detail.as_deref() == Some("ok"))
    })
    .await;
    d
}

/// The same, which then went to sleep and lost its worktree.
async fn asleep_without_its_worktree(
    cli: &ClaudeCli,
    repo: &Path,
    name: &str,
    first: &str,
) -> Dispatched {
    let d = answered_in_a_worktree(cli, repo, name, first).await;
    cli.stop_session(&d.session_id).await.expect("stop");
    until("it to stop", async || {
        let rows = cli.list().await.ok()?;
        rows.into_iter()
            .find(|s| s.session_id == d.session_id && s.pid.is_none())
    })
    .await;
    std::fs::remove_dir_all(repo.join(".claude/worktrees").join(name)).unwrap();
    d
}

/// What the user said in the conversation of session `id`, wherever Claude Code keeps it.
fn user_said(config: &Path, id: &str) -> Vec<String> {
    let mut said = Vec::new();
    for dir in std::fs::read_dir(config.join("projects")).unwrap() {
        let file = dir.unwrap().path().join(format!("{id}.jsonl"));
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for row in text.lines() {
            let row: serde_json::Value = serde_json::from_str(row).unwrap();
            if row["type"] == "user" && row["isMeta"] != true {
                let c = &row["message"]["content"];
                said.push(c.as_str().map_or_else(|| c.to_string(), str::to_owned));
            }
        }
    }
    said
}

/// A session whose worktree is gone is woken by a reply, a message from another session and a respawn: in its
/// project's folder, with its conversation, and each message arrives once.
#[tokio::test]
async fn real_claude_code_goes_on_in_the_project_once_a_worktree_is_gone() {
    if std::env::var_os("POOLTIME_CLAUDE_COMPAT").is_none() {
        return;
    }
    let fake = FakeAnthropic::start().await;
    fake.route("/v1/messages", |r, _| {
        answer(r.json()["stream"].as_bool().unwrap_or(false))
    });
    let dir = tempfile::tempdir().unwrap();
    let (config, cli, _supervisor) = profile(dir.path(), &fake);
    let repo = repo_in(dir.path(), "repo");
    let own = repo_in(dir.path(), "untrusted");
    let tree = own.join(".claude/worktrees/alone");
    std::fs::create_dir_all(&tree).unwrap();
    // All of it now: a Claude Code that runs writes the file too, and could put an older one back.
    trust(&config, &[&repo, &tree]);
    let (replied, woken, running) = tokio::join!(
        asleep_without_its_worktree(&cli, &repo, "replied", "say ok for a reply"),
        asleep_without_its_worktree(&cli, &repo, "woken", "say ok for a message"),
        answered_in_a_worktree(&cli, &repo, "running", "say ok for a respawn"),
    );
    let idle = async |id: &str, not: Option<u32>| {
        until("the session to run in its project", async || {
            let rows = cli.list().await.ok()?;
            rows.into_iter().find(|s| {
                s.session_id == id
                    && s.status == Some(SessionStatus::Idle)
                    && s.pid.is_some_and(|p| Some(p) != not)
            })
        })
        .await
    };

    // One reply from before pooltime could do this, and two at once now.
    pooltime::fleet::claude::jobfiles::queue_prompt(&config, &replied.job_id, "the first one")
        .unwrap();
    let (a, b) = tokio::join!(
        cli.reply_session(&replied.session_id, "the second one"),
        cli.reply_session(&replied.session_id, "the third one"),
    );
    a.expect("a reply");
    b.expect("a reply at the same time");
    let all = ["the first one", "the second one", "the third one"];
    let times = |what: &str| -> usize {
        let said = user_said(&config, &replied.session_id);
        said.iter().map(|s| s.matches(what).count()).sum()
    };
    until("the replies to arrive", async || {
        all.iter().all(|w| times(w) > 0).then_some(())
    })
    .await;
    let row = idle(&replied.session_id, None).await;
    assert_eq!(Path::new(&row.cwd), repo);
    for w in all {
        assert_eq!(
            times(w),
            1,
            "{w}: {:?}",
            user_said(&config, &replied.session_id)
        );
    }
    let whole = fake.requests_to("/v1/messages").iter().any(|r| {
        let m = r.json()["messages"].to_string();
        m.contains("say ok for a reply") && all.iter().all(|w| m.contains(w))
    });
    assert!(whole, "it went on without its conversation");
    // Claude Code tells the session itself where it is now.
    let now = format!("working directory: {} (was ", repo.display());
    let told = |r: &crate::support::fake_anthropic::Recorded| r.json().to_string().contains(&now);
    assert!(fake.requests_to("/v1/messages").iter().any(told), "{now}");

    let mut w = (cli.wake_session(&woken.session_id).await.unwrap()).expect("a session to wake");
    w.restart.take().expect("its start").await.unwrap().unwrap();
    let row = idle(&woken.session_id, None).await;
    assert_eq!(Path::new(&row.cwd), repo);
    drop(w);
    assert_eq!(
        user_said(&config, &woken.session_id),
        ["say ok for a message"]
    );

    // Its folder goes while it runs.
    let before = idle(&running.session_id, None).await;
    std::fs::remove_dir_all(repo.join(".claude/worktrees/running")).unwrap();
    age_transcript(&config, &running.job_id);
    let how = until("the asked-for respawn", async || {
        let how = cli
            .respawn_session(&running.session_id)
            .await
            .expect("respawn");
        (how == "applied").then_some(how)
    })
    .await;
    assert_eq!(how, "applied");
    let row = idle(&running.session_id, before.pid).await;
    assert_eq!(Path::new(&row.cwd), repo);

    // A worktree that was trusted by itself opens nothing in a project that nobody trusted.
    let alone = asleep_without_its_worktree(&cli, &own, "alone", "say ok alone").await;
    let said = cli.reply_session(&alone.session_id, "go on alone").await;
    let said = said.expect_err("Claude Code starts it in an untrusted folder");
    assert!(said.to_string().starts_with(REPLY_QUEUED), "{said}");
    assert_eq!(user_said(&config, &alone.session_id), ["say ok alone"]);

    for d in [&replied, &woken, &running, &alone] {
        cli.stop_session(&d.session_id).await.expect("stop");
        cli.remove_session(&d.session_id).await.expect("remove");
    }
}

/// A session counts as active for a while after its transcript was written: make it old.
fn age_transcript(config: &Path, job: &str) {
    let state = config.join("jobs").join(job).join("state.json");
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(state).unwrap()).unwrap();
    std::fs::File::options()
        .append(true)
        .open(state["linkScanPath"].as_str().expect("linkScanPath"))
        .and_then(|f| f.set_modified(std::time::SystemTime::now() - Duration::from_secs(600)))
        .expect("age the transcript");
}

/// The session's row says which version its process runs, and `claude respawn` (asked for, and by
/// the agent itself when a newer version is installed) gives it a new process.
async fn respawns_an_idle_session(cli: &ClaudeCli, config: &Path, sid: &str) {
    let up = |why: &'static str, not: Option<u32>| async move {
        until(why, async || {
            let rows = cli.list().await.ok()?;
            let s = rows.into_iter().find(|s| s.session_id == sid)?;
            let idle = s.status == Some(SessionStatus::Idle);
            (idle && s.claude.is_some() && s.pid != not).then_some(s)
        })
        .await
    };
    let before = up("the running session's version", None).await;
    let version = before.claude.unwrap().version;
    let installed = std::process::Command::new("claude")
        .arg("--version")
        .output()
        .unwrap();
    let installed = String::from_utf8_lossy(&installed.stdout).into_owned();
    assert!(
        installed.starts_with(&version),
        "{version} is not {installed}"
    );
    let how = until("the asked-for respawn", async || {
        let how = cli.respawn_session(sid).await.expect("respawn");
        (how == "applied").then_some(how)
    })
    .await;
    assert_eq!(how, "applied");
    let asked = up("the session after the asked-for respawn", before.pid).await;
    age_transcript(config, &asked.job_id);
    let t0 = Instant::now();
    let after = until("the automatic respawn", async || {
        let mut rows = cli.list().await.ok()?;
        cli.respawn_pass(
            &mut rows,
            Some("999.0.0"),
            Some(Duration::ZERO),
            true,
            || (),
        );
        rows.into_iter()
            .find(|s| s.session_id == sid && s.pid.is_some() && s.pid != asked.pid)
    })
    .await;
    assert!(after.claude.is_some());
    eprintln!("an idle session was respawned in {:?}", t0.elapsed());
}

fn dump() -> bool {
    std::env::var_os("POOLTIME_COMPAT_DUMP").is_some()
}

fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: `fds` holds two ints for pipe(2) to fill.
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    // SAFETY: pipe(2) just opened both and nothing else owns them.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

const ROWS: u16 = 45;
const COLS: u16 = 160;

/// A pty of the screen's size, only for the relay to read its size from.
fn sized() -> (OwnedFd, OwnedFd) {
    let (mut m, mut s) = (0, 0);
    let ws = libc::winsize {
        ws_row: ROWS,
        ws_col: COLS,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid out-pointers; the winsize is only read.
    let rc = unsafe {
        libc::openpty(
            &mut m,
            &mut s,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws as *const _ as *mut _,
        )
    };
    assert_eq!(rc, 0);
    // SAFETY: openpty just opened both.
    unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) }
}

/// Claude Code in a pty through the view's relay, its output on a `vt100` screen.
struct Term {
    keys: Option<OwnedFd>,
    screen: Arc<Mutex<vt100::Parser>>,
    relay: Option<JoinHandle<std::io::Result<End>>>,
    _size: (OwnedFd, OwnedFd),
}

impl Term {
    fn start(config: &Path, repo: &Path, args: &[&str]) -> Term {
        let mut argv = vec![
            "env".to_string(),
            format!("CLAUDE_CONFIG_DIR={}", config.display()),
            "claude".into(),
        ];
        argv.extend(args.iter().map(|a| a.to_string()));
        let (in_r, in_w) = pipe();
        let (out_r, out_w) = pipe();
        let size = sized();
        let size_fd = size.1.as_raw_fd();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            ROWS.try_into().unwrap(),
            COLS.try_into().unwrap(),
            0,
        )));
        let feed = screen.clone();
        std::thread::spawn(move || {
            let mut f = std::fs::File::from(out_r);
            let mut buf = [0u8; 65536];
            while let Ok(n) = std::io::Read::read(&mut f, &mut buf) {
                if n == 0 {
                    break;
                }
                feed.lock().unwrap().process(&buf[..n]);
            }
        });
        let repo = repo.to_path_buf();
        let relay = std::thread::spawn(move || {
            let io = relay::PtyIo {
                input: in_r.as_raw_fd(),
                output: out_w.as_raw_fd(),
                size_from: Some(size_fd as RawFd),
                winch: None,
                ending: None,
                paste: None,
                open: None,
                own: &[],
                news: None,
                top: None,
            };
            let end = relay::run_pty(&argv, Some(&repo), io, false, None);
            drop((in_r, out_w));
            end
        });
        Term {
            keys: Some(in_w),
            screen,
            relay: Some(relay),
            _size: size,
        }
    }

    fn send(&self, keys: &[u8]) {
        let fd = self.keys.as_ref().unwrap().as_raw_fd();
        // SAFETY: a valid buffer of the length passed.
        let n = unsafe { libc::write(fd, keys.as_ptr().cast(), keys.len()) };
        assert_eq!(n, keys.len() as isize);
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Wait up to `secs` for `ok` to hold on the screen; panics with the screen when it doesn't.
    fn wait(&self, what: &str, secs: u64, ok: impl Fn(&vt100::Screen) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if ok(self.screen.lock().unwrap().screen()) {
                if dump() {
                    eprintln!("== {what}\n{}", self.text());
                }
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; the screen:\n{}",
                self.text()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn settle(&self) {
        std::thread::sleep(Duration::from_millis(700));
    }

    /// How the relay ended, if it has within `secs`.
    fn ended(&mut self, secs: u64) -> Option<End> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if self.relay.as_ref().is_some_and(|r| r.is_finished()) {
                return Some(self.relay.take().unwrap().join().unwrap().expect("relay"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    /// Leave with Ctrl+] (the relay's detach key).
    fn close(mut self) {
        if self.relay.is_some() {
            self.send(b"\x1d");
            let _ = self.ended(10);
        }
        self.keys.take();
    }
}

fn prompt_shown(s: &vt100::Screen) -> bool {
    s.contents()
        .lines()
        .any(|l| l.trim_start().starts_with('❯'))
}

/// `←` at an empty prompt leaves at once; with text typed it stays in the session (it moves
/// the cursor), and leaves again once the prompt is cleared.
fn attach_leaves_on_left_arrow(config: &Path, repo: &Path, job: &str) {
    let mut t = Term::start(config, repo, &["attach", job]);
    t.wait("the attached session's prompt", 60, relay::prompt_is_empty);
    t.settle();
    t.send(b"\x1b[D");
    assert!(
        matches!(t.ended(5), Some(End::Returned)),
        "← at an empty prompt did not leave; the screen:\n{}",
        t.text()
    );

    let mut t = Term::start(config, repo, &["attach", job]);
    t.wait("the attached session's prompt", 60, relay::prompt_is_empty);
    t.settle();
    t.send(b"compat words");
    t.wait("the typed text", 10, |s| {
        s.contents().contains("compat words") && !relay::prompt_is_empty(s)
    });
    t.send(b"\x1b[D");
    assert!(
        t.ended(2).is_none(),
        "← with text typed left the session; the screen:\n{}",
        t.text()
    );
    // Ctrl+U clears to the start of the line; the cursor moved one left, so End first.
    t.send(b"\x05\x15");
    t.wait("the cleared prompt", 10, relay::prompt_is_empty);
    t.settle();
    t.send(b"\x1b[D");
    assert!(
        matches!(t.ended(5), Some(End::Returned)),
        "← at a cleared prompt did not leave; the screen:\n{}",
        t.text()
    );
}

/// Text from `claude agents` the view copies (`src/fleet/view/ui.rs`); when Claude Code rewords
/// it, the view should follow.
const AGENT_VIEW_TEXT: &[&str] = &["describe a task for a new session", "? for shortcuts"];

fn agent_view_shows_what_the_view_mirrors(config: &Path, repo: &Path) {
    let t = Term::start(config, repo, &["agents"]);
    t.wait("agent view", 60, |s| {
        AGENT_VIEW_TEXT.iter().all(|w| s.contents().contains(w))
    });
    let text = t.text();
    assert!(
        text.contains("compat"),
        "the session is not listed:\n{text}"
    );
    // The name is tinted with the colour set in state.json (a background behind it).
    let tinted = {
        let p = t.screen.lock().unwrap();
        let s = p.screen();
        let (rows, cols): (u16, u16) = (s.size().0.into(), s.size().1.into());
        (0..rows).any(|r| {
            let line: Vec<_> = (0..cols).filter_map(|c| s.cell(r, c)).collect();
            line.windows(6).any(|w| {
                w.iter().map(|c| c.contents()).collect::<String>() == "compat"
                    && w.iter().all(|c| c.bgcolor() != vt100::Color::Default)
            })
        })
    };
    assert!(tinted, "the session's name is not tinted:\n{text}");
    t.close();
}

#[derive(serde::Deserialize, serde::Serialize, Clone)]
struct Command {
    name: String,
    kind: String,
    description: String,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Commands {
    claude_code: String,
    commands: Vec<Command>,
}

/// `/name  description` rows of the `/` menu on screen.
fn menu_rows(s: &vt100::Screen) -> Vec<(String, String)> {
    s.contents()
        .lines()
        .filter_map(|l| {
            let l = l.trim_start().trim_start_matches('❯').trim_start();
            let rest = l.strip_prefix('/')?;
            let (name, desc) = rest.split_once("  ").unwrap_or((rest, ""));
            let name = name.trim();
            (!name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_:".contains(c)))
            .then(|| (name.to_owned(), desc.trim().to_owned()))
        })
        .collect()
}

/// Every command in the `/` menu of a config dir with no skills or plugins of its own: Claude
/// Code's built-in commands and bundled skills, the list `cc_commands.json` carries.
fn slash_commands_match_cc_commands_json(config: &Path, repo: &Path) {
    let t = Term::start(config, repo, &[]);
    t.wait("the prompt", 60, prompt_shown);
    t.settle();
    t.send(b"/");
    t.wait("the / menu", 10, |s| menu_rows(s).len() > 3);
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut quiet = 0;
    while quiet < 12 && seen.len() < 400 {
        let before = seen.len();
        for (name, desc) in menu_rows(t.screen.lock().unwrap().screen()) {
            if !seen.iter().any(|(n, _)| *n == name) {
                seen.push((name, desc));
            }
        }
        quiet = if seen.len() == before { quiet + 1 } else { 0 };
        t.send(b"\x1b[B");
        std::thread::sleep(Duration::from_millis(120));
    }
    t.send(b"\x1b\x15");
    t.close();

    let shipped: Commands =
        serde_json::from_str(include_str!("../../src/fleet/view/cc_commands.json")).unwrap();
    let version = std::process::Command::new("claude")
        .arg("--version")
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_owned()
        })
        .unwrap_or_default();
    let found: Vec<Command> = seen
        .iter()
        .map(|(name, desc)| {
            let old = shipped.commands.iter().find(|c| c.name == *name);
            Command {
                name: name.clone(),
                kind: old.map_or("command".into(), |c| c.kind.clone()),
                description: old.map_or(desc.clone(), |c| c.description.clone()),
            }
        })
        .collect();
    if let Some(out) = std::env::var_os("POOLTIME_CC_COMMANDS_OUT") {
        let mut sorted = found.clone();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        let file = Commands {
            claude_code: version.clone(),
            commands: sorted,
        };
        std::fs::write(
            PathBuf::from(out),
            serde_json::to_string_pretty(&file).unwrap() + "\n",
        )
        .unwrap();
    }
    let names = |cs: &[Command]| {
        let mut v: Vec<String> = cs.iter().map(|c| c.name.clone()).collect();
        v.sort();
        v
    };
    let (have, want) = (names(&shipped.commands), names(&found));
    let new: Vec<&String> = want.iter().filter(|n| !have.contains(n)).collect();
    let gone: Vec<&String> = have.iter().filter(|n| !want.contains(n)).collect();
    assert!(
        new.is_empty() && gone.is_empty(),
        "Claude Code {version}'s slash commands changed: new {new:?}, gone {gone:?}. Regenerate \
         src/fleet/view/cc_commands.json with POOLTIME_CC_COMMANDS_OUT."
    );
}

/// Another session's message wakes a session, and its user's reply comes in the same moment: Claude Code
/// clears what is queued as it starts, so a reply queued then is lost.
#[tokio::test]
async fn real_claude_code_gets_a_reply_sent_while_a_message_wakes_it() {
    if std::env::var_os("POOLTIME_CLAUDE_COMPAT").is_none() {
        eprintln!("skipped: set POOLTIME_CLAUDE_COMPAT=1 to run");
        return;
    }
    let fake = FakeAnthropic::start().await;
    fake.route("/v1/messages", |r, _| {
        answer(r.json()["stream"].as_bool().unwrap_or(false))
    });
    let dir = tempfile::tempdir().unwrap();
    let (config, cli, _supervisor) = profile(dir.path(), &fake);
    let repo = repo_in(dir.path(), "repo");
    trust(&config, &[&repo]);
    let d = cli.dispatch(&repo, "both", "say ok").await.unwrap();
    let id = &d.session_id;
    let row = async || {
        let all = cli.list().await.ok()?;
        all.into_iter().find(|s| s.session_id == *id)
    };
    for (n, after) in [0, 10, 60].into_iter().enumerate() {
        until("idle", async || {
            row()
                .await
                .filter(|s| s.status == Some(SessionStatus::Idle))
        })
        .await;
        cli.stop_session(id).await.unwrap();
        until("stopped", async || row().await.filter(|s| s.pid.is_none())).await;
        let woken = cli.wake_session(id).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(after)).await;
        let text = format!("reply number {n} here");
        cli.reply_session(id, &text).await.unwrap();
        drop(woken);
        let times = || -> usize {
            let said = user_said(&config, id);
            said.iter().map(|s| s.matches(&text).count()).sum()
        };
        until("the reply", async || (times() > 0).then_some(())).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(times(), 1, "sent {after} ms after the message");
    }
}
