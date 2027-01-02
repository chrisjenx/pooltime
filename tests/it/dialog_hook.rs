//! `pooltime agent dialog-hook` as a process of its own, against the agent's real listener: a question
//! that is open while the agent restarts can still be answered.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pooltime::fleet::agent::dialogs::{listen, Serves};
use pooltime::fleet::agent::profiles::ProfileSet;
use pooltime::fleet::agent::{self, AgentConfig};
use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::dialog::DialogAnswer;
use pooltime::fleet::plan::Answer;
use pooltime::fleet::prompt::Verdict;
use pooltime::fleet::proto::{capability, SessionInfo, SessionState, MOVED_ON};
use pooltime::fleet::server::auth::{CodeTrust, Role, JOIN_TTL};
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use crate::fleet_server::{machine, start, Fleet};
use crate::support::{eventually, procs};

pub(crate) const SID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
/// Far more than anything here takes.
const LONG: Duration = Duration::from_secs(60);

/// A pooltime home whose agent serves one made-up profile, with a session in it.
pub(crate) struct Home {
    pub(crate) root: PathBuf,
    transcript: PathBuf,
    cfg: AgentConfig,
    _tmp: tempfile::TempDir,
}

/// An agent, as far as the hooks go.
struct Agent {
    profiles: Arc<ProfileSet>,
    task: tokio::task::JoinHandle<()>,
}

/// Killed when a test fails.
pub(crate) struct Hook(Child);

impl Drop for Hook {
    fn drop(&mut self) {
        // Its shell and the hook itself. Not once it ended, when the number may be another's.
        if let Ok(None) = self.0.try_wait() {
            // SAFETY: plain call; the group is this child's own.
            unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
        }
        let _ = self.0.wait();
    }
}

impl Home {
    pub(crate) fn new() -> Home {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (profile, fleet) = (root.join("claude"), root.join("fleet"));
        let job = profile.join("jobs/job1");
        let project = profile.join("projects/-w-shop");
        for dir in [&job, &project, &fleet] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for dir in [&root, &fleet] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let state = json!({"sessionId": SID, "state": "blocked"});
        std::fs::write(job.join("state.json"), state.to_string()).unwrap();
        let toml = format!(
            "server = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"m\"\n\
             cert = \"cert.pem\"\nclaude_config_dir = {profile:?}\n[prompts]\nanswers = true\n"
        );
        std::fs::write(AgentConfig::path(&fleet), toml).unwrap();
        procs::with_pooltime(&root.join("bin"));
        Home {
            transcript: project.join(format!("{SID}.jsonl")),
            cfg: AgentConfig::load(&fleet).unwrap(),
            root,
            _tmp: tmp,
        }
    }

    pub(crate) fn row(&self, v: Value) {
        append(&self.transcript, &v);
    }

    /// Its agent, joined to a fleet.
    pub(crate) fn serves(&self) -> Stops {
        let mut cli = ClaudeCli::new(vec!["sh".into(), self.claude()]);
        cli.config_dir = self.cfg.claude_config_dir.clone();
        let run = agent::run(self.cfg.clone(), cli, std::future::pending::<()>());
        Stops(tokio::spawn(async move {
            let _ = run.await;
        }))
    }

    /// Joins the fleet of `f` as `mini-1`.
    pub(crate) async fn join(&mut self, f: &Fleet) {
        let fleet = self.root.join("fleet");
        std::fs::remove_file(AgentConfig::path(&fleet)).unwrap();
        let trust = CodeTrust::Pinned(&f.fingerprint);
        let code = (f.auth.auth)
            .create_join_code(Role::Machine, "mini-1", JOIN_TTL, &f.base, trust)
            .unwrap();
        agent::join(&fleet, &code).await.unwrap();
        self.cfg = AgentConfig::load(&fleet).unwrap();
        self.cfg.claude = vec!["sh".into(), self.claude()];
        self.cfg.claude_config_dir = Some(self.root.join("claude"));
        self.cfg.auto_update = false;
        self.cfg.cleanup.enabled = false;
    }

    /// A Claude Code that lists the session.
    fn claude(&self) -> String {
        let row = json!([{"id": "job1", "sessionId": SID, "name": "cards", "cwd": self.root,
            "kind": "background", "state": "blocked", "pid": std::process::id()}]);
        let script = format!("case \"$1\" in\n  --version) echo '2.1.99 (Claude Code)' ;;\n  agents) echo '{row}' ;;\nesac\n");
        let path = self.root.join("claude.sh");
        std::fs::write(&path, script).unwrap();
        path.to_string_lossy().into()
    }

    /// Its agent, once hooks can reach it: a permission prompt's hook that finds nobody there on its
    /// first try ends, as in a session with no agent.
    async fn agent(&self) -> Agent {
        let base = ClaudeCli::new(vec!["/nonexistent/claude".into()]);
        let profiles = Arc::new(ProfileSet::new(&self.cfg, &base, &self.root).unwrap());
        // A fleet server that lists every prompt this agent has.
        let prompts = profiles.prompts().clone();
        let reach = move || {
            let ids = prompts.list(SID).into_iter().map(|p| p.id).collect();
            Box::pin(std::future::ready(Some(ids))) as futures_util::future::BoxFuture<'static, _>
        };
        let on = Serves {
            dialogs: true,
            prompts: Some(Arc::new(reach)),
        };
        let fleet = self.root.join("fleet");
        let task = tokio::spawn(listen(profiles.clone(), fleet, on, Arc::default()));
        until("the agent", || profiles.dialogs().listening()).await;
        Agent { profiles, task }
    }

    /// The hook as Claude Code runs it, beside the open question.
    pub(crate) fn hook(&self, questions: &Value) -> Hook {
        Hook(run_hook(&self.root, &self.input(questions)))
    }

    /// What Claude Code's process says of the session.
    fn status(&self, status: &str) {
        let v = json!({"pid": 7, "sessionId": SID, "status": status,
            "waitingFor": "permission prompt", "unwatched": true});
        let dir = self.root.join("claude/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("7.tmp"), v.to_string()).unwrap();
        std::fs::rename(
            dir.join("7.tmp"),
            dir.join(format!("{}.json", std::process::id())),
        )
        .unwrap();
    }

    fn input(&self, questions: &Value) -> String {
        json!({"session_id": SID, "transcript_path": self.transcript,
            "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion",
            "tool_input": {"questions": questions}})
        .to_string()
    }
}

fn append(transcript: &Path, row: &Value) {
    let mut open = std::fs::File::options();
    let mut f = (open.create(true).append(true).open(transcript)).unwrap();
    writeln!(f, "{row}").unwrap();
}

/// Run the plugin's own command line as Claude Code does: in a shell with a process group of its own.
fn run_hook(home: &Path, input: &str) -> Child {
    run(&procs::question_hook(), home, input)
}

fn run(command: &str, home: &Path, input: &str) -> Child {
    let mut c = Command::new("/bin/sh");
    c.args(["-c", command])
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", home.join("bin").display()),
        )
        .env("POOLTIME_HOME", home)
        .env("HOME", home)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = procs::spawn(&mut c);
    let mut to = child.stdin.take().unwrap();
    to.write_all(input.as_bytes()).unwrap();
    child
}

impl Agent {
    /// The dialog that a hook waits beside here.
    fn waits(&self) -> Option<String> {
        let mut all = [SessionInfo {
            session_id: SID.into(),
            ..SessionInfo::default()
        }];
        self.profiles.dialogs().mark(&mut all);
        let [s] = all;
        s.dialog_hook
    }

    /// Until a hook waits here beside the dialog `id`.
    async fn has(&self, id: &str) {
        until("the hook", || self.waits().as_deref() == Some(id)).await;
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

async fn until(what: &str, mut is: impl FnMut() -> bool) {
    let end = Instant::now() + LONG;
    while !is() {
        assert!(Instant::now() < end, "{what} never came");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What a hook that ended printed.
pub(crate) async fn printed(mut hook: Hook) -> String {
    use std::io::Read;
    until("the end of the hook", || {
        hook.0.try_wait().unwrap().is_some()
    })
    .await;
    let mut out = String::new();
    let mut from = hook.0.stdout.take().unwrap();
    from.read_to_string(&mut out).unwrap();
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_open_while_the_agent_restarts_is_answered_after_it() {
    let home = Home::new();
    let questions = json!([
        {"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]},
        {"question": "Which size?", "options": [{"label": "S"}, {"label": "M"}]}]);
    home.row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    let first = home.agent().await;
    let hook = home.hook(&questions);
    first.has("t1").await;
    first.stop().await;
    // And once more, with none there for a while.
    let second = home.agent().await;
    second.has("t1").await;
    second.stop().await;
    let last = home.agent().await;
    last.has("t1").await;

    let answers: Vec<DialogAnswer> = [("Which color?", "Blue"), ("Which size?", "M")]
        .map(|(question, label)| DialogAnswer {
            question: question.into(),
            picked: vec![label.into()],
            ..DialogAnswer::default()
        })
        .into();
    let images: &Path = &home.root.join("img");
    let dialogs = last.profiles.dialogs().clone();
    let session = async {
        let out: Value = serde_json::from_str(&printed(hook).await).unwrap();
        let updated = &out["hookSpecificOutput"]["decision"]["updatedInput"];
        let answers = json!({"Which color?": "Blue", "Which size?": "M"});
        assert_eq!(updated["answers"], answers);
        home.row(
            json!({"type": "user", "toolUseResult": {"answers": answers}, "message":
            {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "x"}]}}),
        );
    };
    let to = (images, None);
    let answer = dialogs.answer(SID, &home.transcript, "t1", &answers, &[], to);
    let (r, ()) = tokio::join!(answer, session);
    assert!(r.ok, "{r:?}");
    last.stop().await;
}

/// The session at a dialog, and the one whose board has its question, which is down or at work: what the
/// owner presses reaches the dialog from the server, and the other hears nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_pressed_while_the_boards_session_is_down_or_busy_is_the_owners_and_ends_the_question(
) {
    for down in [true, false] {
        answered_past_the_board(down).await;
    }
}

async fn answered_past_the_board(down: bool) {
    // Its machine is down once it has said nothing for so long; the other's agent asks all the time.
    let mut settings = Settings::default();
    if down {
        settings.stale_after = Duration::from_secs(5);
    }
    let f = start(settings).await;
    let mut home = Home::new();
    home.join(&f).await;
    let questions = json!([{"question": "Merge #12?", "header": "Merge", "options": [
        {"label": "Yes", "description": "It goes to main"}, {"label": "No"}]}]);
    home.row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    let _agent = home.serves();
    let mini = with_the_board(&f).await;

    let view = f.join(Role::View, "phone").await;
    let hook = home.hook(&questions);
    eventually("the hook waits beside the dialog", || async {
        let snap: Value = (f.req("GET", "/fleet/v1/sessions", Some(&view), None).await)
            .json()
            .await
            .unwrap_or(Value::Null);
        let all = snap["sessions"].as_array().cloned().unwrap_or_default();
        all.iter()
            .any(|s| s["session_id"] == SID && s["dialog_hook"] == "t1")
            && all.iter().any(|s| s["session_id"] == "mini-2-s0") != down
    })
    .await;

    let path = format!("/fleet/v1/sessions/{SID}/reply");
    let body = |description: &str, id: &str| {
        json!({"text": "Yes", "send_id": id, "dialog": "t1",
            "answers": [{"question": "Merge #12?", "picked": ["Yes"]}],
            "shown": [{"question": "Merge #12?", "options": [
                {"label": "Yes", "description": description}, {"label": "No"}]}]})
    };
    // A board that said something else of it, first and on a repeat; and a machine's own word.
    for ago in [Value::Null, json!(900)] {
        let mut other = body("Nothing happens", "a-0");
        other["tried_ms_ago"] = ago;
        let r = f.req("POST", &path, Some(&view), Some(other)).await;
        assert_eq!(r.status(), 409);
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["code"], "not_as_shown", "{v}");
    }
    if !down {
        let own = body("It goes to main", "a-0");
        let r = f.req("POST", &path, Some(&mini), Some(own)).await;
        assert_eq!(r.status(), 403);
    }

    let session = async {
        let out: Value = serde_json::from_str(&printed(hook).await).unwrap();
        let updated = &out["hookSpecificOutput"]["decision"]["updatedInput"];
        assert_eq!(updated["answers"], json!({"Merge #12?": "Yes"}));
        home.row(json!({"type": "user", "toolUseResult": {"answers": updated["answers"]},
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "x"}]}}));
    };
    let pressed = body("It goes to main", "a-1");
    let press = f.req("POST", &path, Some(&view), Some(pressed.clone()));
    let (r, ()) = tokio::join!(press, session);
    let status = r.status();
    let v: Value = r.json().await.unwrap();
    assert_eq!(
        (status.as_u16(), &v["result"]["ok"]),
        (200, &json!(true)),
        "{v}"
    );

    // Nothing is asked any more, and the same press again changes nothing.
    let rows = pooltime::fleet::claude::peek::dialogs(&home.transcript).unwrap();
    assert!(rows.open.is_empty() && rows.done.len() == 1);
    let r = f.req("POST", &path, Some(&view), Some(pressed)).await;
    assert_eq!(r.status(), 200);
    hears_nothing(&f, &mini).await;
}

/// The session with the board, on another machine that takes everything a machine can: its token.
async fn with_the_board(f: &Fleet) -> String {
    let mini = f.join(Role::Machine, "mini-2").await;
    let mut board = machine("mini-2", &["app"], 1);
    board.sessions[0].state = SessionState::Working;
    let all = [
        capability::REPLY,
        capability::DIALOG_ANSWERS,
        capability::SHOWN_ANSWERS,
        capability::REPLY_AFTER,
    ];
    board.capabilities.extend(all.map(str::to_owned));
    f.report(&mini, &board).await;
    mini
}

async fn hears_nothing(f: &Fleet, mini: &str) {
    let path = "/fleet/v1/commands?wait=0";
    let sent: Value = (f.req("GET", path, Some(mini), None).await)
        .json()
        .await
        .unwrap();
    assert_eq!(sent, json!([]), "to the board's session");
}

/// Claude Code's background service for the profile of a [`Home`], which gives its session what it is
/// told and answers `ok`.
struct Service {
    dir: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Service {
    fn of(home: &Home) -> Service {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let uid = pooltime::fsutil::uid();
        let sock = pooltime::fleet::claude::reply::control_socket(&home.root.join("claude"), uid);
        let dir = sock.parent().unwrap().to_owned();
        assert!(pooltime::fsutil::ensure_private_dir(dir.parent().unwrap()));
        assert!(pooltime::fsutil::ensure_private_dir(&dir));
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let transcript = home.transcript.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let _ = BufReader::new(read).read_line(&mut line).await;
                let asked: Value = serde_json::from_str(&line).unwrap();
                if asked["op"] == "reply" {
                    let text = &asked["text"];
                    for row in [
                        json!({"type": "queue-operation", "operation": "enqueue", "content": text}),
                        json!({"type": "queue-operation", "operation": "dequeue"}),
                        json!({"type": "user", "uuid": "u-3", "parentUuid": "u-2",
                               "origin": {"kind": "human"}, "message": {"content": text}}),
                    ] {
                        append(&transcript, &row);
                    }
                }
                let says = json!({"ok": true, "present": true, "alive": true});
                let _ = write.write_all(format!("{says}\n").as_bytes()).await;
            }
        });
        Service { dir, task }
    }
}

/// The session asked in its text, and the one whose board has its question is down or at work: what the
/// owner presses is the asking session's next message, as its user's own, and the other hears nothing of
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_to_a_sessions_text_is_its_users_next_message_while_the_boards_session_is_down_or_busy(
) {
    for down in [true, false] {
        told_past_the_board(down).await;
    }
}

async fn told_past_the_board(down: bool) {
    let mut settings = Settings::default();
    if down {
        settings.stale_after = Duration::from_secs(5);
    }
    let f = start(settings).await;
    let mut home = Home::new();
    home.join(&f).await;
    home.row(
        json!({"type": "user", "uuid": "u-1", "origin": {"kind": "human"},
        "message": {"content": "Look at #12"}}),
    );
    let fmt = &time::format_description::well_known::Rfc3339;
    let now = time::OffsetDateTime::now_utc().format(fmt).unwrap();
    home.row(
        json!({"type": "assistant", "uuid": "u-2", "parentUuid": "u-1", "timestamp": now, "message": {
        "id": "m-1", "content": [{"type": "text", "text": "It is fine.\n\nShall I merge #12?"}]}}),
    );
    let me = std::process::id();
    let sessions = home.root.join("claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let idle = json!({"pid": me, "sessionId": SID, "jobId": "job1", "status": "idle"});
    std::fs::write(sessions.join(format!("{me}.json")), idle.to_string()).unwrap();
    let _service = Service::of(&home);
    let _agent = home.serves();
    let mini = with_the_board(&f).await;
    let view = f.join(Role::View, "phone").await;
    eventually("the session, and the board's gone or there", || async {
        let snap: Value = (f.req("GET", "/fleet/v1/sessions", Some(&view), None).await)
            .json()
            .await
            .unwrap_or(Value::Null);
        let all = snap["sessions"].as_array().cloned().unwrap_or_default();
        all.iter().any(|s| s["session_id"] == SID)
            && all.iter().any(|s| s["session_id"] == "mini-2-s0") != down
    })
    .await;

    // What the view shows its owner first.
    let post = |what: &str, who: &str, body: Value| {
        let (path, who) = (format!("/fleet/v1/sessions/{SID}/{what}"), who.to_owned());
        let f = &f;
        async move {
            let r = f.req("POST", &path, Some(&who), Some(body)).await;
            let status = r.status().as_u16();
            (status, r.json::<Value>().await.unwrap_or(Value::Null))
        }
    };
    let (_, v) = post("peek", &view, json!({})).await;
    let last = &v["result"]["peek"]["last"];
    let want = json!({"id": "u-2", "text": "It is fine.\n\nShall I merge #12?"});
    assert_eq!(*last, want, "{v}");

    let body = |id: &str, label: &str| {
        json!({"text": label, "send_id": id, "after": {"id": "u-2", "line": "Shall I merge #12?"},
            "answers": [{"question": "Shall I merge #12?", "picked": [label]}]})
    };
    if !down {
        let (status, _) = post("reply", &mini, body("a-0", "Yes")).await;
        assert_eq!(status, 403);
    }
    let (status, v) = post("reply", &view, body("a-0", "Yes, all of them")).await;
    assert_eq!((status, &v["code"]), (409, &json!("not_as_shown")), "{v}");
    // As a view does: another test here may have told a session of this name something just now.
    let end = Instant::now() + LONG;
    let (status, v) = loop {
        let (status, v) = post("reply", &view, body("a-1", "Yes")).await;
        if v["code"] != "try_again" || Instant::now() > end {
            break (status, v);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!((status, &v["result"]["ok"]), (200, &json!(true)), "{v}");
    // The same press again, and another one.
    let mut again = body("a-1", "Yes");
    again["tried_ms_ago"] = json!(900);
    let (status, v) = post("reply", &view, again).await;
    assert_eq!((status, &v["result"]["ok"]), (200, &json!(true)), "{v}");
    let (status, v) = post("reply", &view, body("a-2", "No")).await;
    assert_eq!((status, &v["code"]), (409, &json!("answered_first")), "{v}");

    let rows = std::fs::read_to_string(&home.transcript).unwrap();
    let rows = rows.lines().map(|l| serde_json::from_str(l).unwrap());
    let told: Vec<Value> = rows.filter(|r: &Value| r["type"] == "user").collect();
    assert_eq!(told.len(), 2);
    let text = "You asked: “Shall I merge #12?”\n\nYes";
    assert_eq!(told[1]["message"]["content"], text);
    hears_nothing(&f, &mini).await;
}

/// Ends the task it has.
pub(crate) struct Stops(tokio::task::JoinHandle<()>);

impl Drop for Stops {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The same beside a plan: approved with its own input, or sent back with the owner's words.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_open_while_the_agent_restarts_is_answered_after_it() {
    for (words, result) in [
        ("yes", "User has approved your plan."),
        (
            "tests first",
            &*pooltime::fleet::plan::refusal("tests first"),
        ),
    ] {
        let home = Home::new();
        let plan = json!({"plan": "1. Do it.", "planFilePath": "/p.md"});
        home.row(json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "p1", "name": "ExitPlanMode", "input": plan}]}}));
        let input = json!({"session_id": SID, "transcript_path": home.transcript,
            "hook_event_name": "PermissionRequest", "tool_name": "ExitPlanMode",
            "tool_input": plan});
        let shows = |a: &Agent| {
            let mut all = [SessionInfo {
                session_id: SID.into(),
                ..SessionInfo::default()
            }];
            a.profiles.dialogs().mark(&mut all);
            all[0].plan.as_ref().map(|p| (p.id.clone(), p.text.clone()))
        };
        let want = Some(("p1".to_owned(), "1. Do it.".to_owned()));
        let first = home.agent().await;
        let hook = Hook(run_hook(&home.root, &input.to_string()));
        until("the hook", || shows(&first) == want).await;
        first.stop().await;
        let second = home.agent().await;
        until("the hook again", || shows(&second) == want).await;
        let session = async {
            let out: Value = serde_json::from_str(&printed(hook).await).unwrap();
            let decision = &out["hookSpecificOutput"]["decision"];
            let yes = words == "yes";
            match yes {
                true => assert_eq!(
                    decision,
                    &json!({"behavior": "allow", "updatedInput": plan})
                ),
                false => assert_eq!(decision["behavior"], "deny"),
            }
            home.row(
                json!({"type": "user", "message": {"content": [{"type": "tool_result",
                "tool_use_id": "p1", "is_error": !yes, "content": result}]}}),
            );
        };
        let plans = &second.profiles.dialogs().plans;
        let answer = plans.answer(SID, &home.transcript, Answer::of("p1", words));
        let (r, ()) = tokio::join!(answer, session);
        r.unwrap();
        second.stop().await;
    }
}

/// The same beside a permission prompt, one that the session shows and one that the hook hides.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_permission_prompt_open_while_the_agent_restarts_is_answered_after_it() {
    for subagent in [false, true] {
        let home = Home::new();
        home.row(json!({"type": "user", "message": {"content": "go"}}));
        home.status(if subagent { "busy" } else { "waiting" });
        let mut input = json!({"session_id": SID, "transcript_path": home.transcript, "cwd": "/w",
            "hook_event_name": "PermissionRequest", "permission_mode": "default",
            "tool_name": "Bash", "tool_input": {"command": "git push"}});
        if subagent {
            input["agent_id"] = json!("a1");
            let its = home.transcript.with_extension("").join("subagents");
            std::fs::create_dir_all(&its).unwrap();
            std::fs::copy(&home.transcript, its.join("agent-a1.jsonl")).unwrap();
        }
        let list = |a: &Agent| a.profiles.prompts().list(SID);
        let first = home.agent().await;
        let command = procs::prompt_hook();
        let hook = Hook(run(&command, &home.root, &input.to_string()));
        until("the hook", || !list(&first).is_empty()).await;
        let before = list(&first).remove(0);
        first.stop().await;
        let second = home.agent().await;
        until("the hook again", || !list(&second).is_empty()).await;
        assert_eq!(list(&second), std::slice::from_ref(&before));

        let prompts = second.profiles.prompts().clone();
        let yes = || Verdict {
            allow: true,
            digest: before.digest.clone(),
            words: None,
        };
        let session = async {
            let out: Value = serde_json::from_str(&printed(hook).await).unwrap();
            let said = &out["hookSpecificOutput"]["decision"]["behavior"];
            assert_eq!(said, "allow");
            home.status("busy");
        };
        let answer = prompts.answer(SID, &before.id, yes());
        let (r, ()) = tokio::join!(answer, session);
        assert!(r.ok, "{r:?}");
        let again = prompts.answer(SID, &before.id, yes()).await;
        assert_eq!(again.error.as_deref(), Some(MOVED_ON), "once");
        second.stop().await;
    }
}

/// Answered in the session while no agent was there: the hook ends by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_ends_when_its_question_was_answered_without_an_agent() {
    let home = Home::new();
    let questions = json!([{"question": "Which color?", "options": [{"label": "Red"}]}]);
    home.row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    let agent = home.agent().await;
    let hook = home.hook(&questions);
    agent.has("t1").await;
    agent.stop().await;
    home.row(json!({"type": "user", "message": {"content": [
        {"type": "tool_result", "tool_use_id": "t1", "content": "x"}]}}));
    assert_eq!(printed(hook).await, "");
}

const CLAUDE_CODE: &str = "POOLTIME_TEST_AS_CLAUDE_CODE";

/// Claude Code, for the test below, and no test by itself: it runs the hook of the home it is given
/// and reads what that prints.
#[test]
fn claude_code_beside_a_question() {
    use std::io::Read;
    let Some(home) = std::env::var_os(CLAUDE_CODE).map(PathBuf::from) else {
        return;
    };
    let input = std::fs::read_to_string(home.join("input.json")).unwrap();
    let mut shell = run_hook(&home, &input);
    let _ = (shell.stdout.take().unwrap()).read_to_string(&mut String::new());
    let _ = shell.wait();
}

/// Claude Code is killed, and the shell it ran the hook in lives on. The hook ends all the same: an
/// answer would go to it, and so to nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hook_ends_when_claude_code_is_killed() {
    let home = Home::new();
    let questions = json!([{"question": "Which color?", "options": [{"label": "Red"}]}]);
    home.row(json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
         "input": {"questions": questions}}]}}));
    std::fs::write(home.root.join("input.json"), home.input(&questions)).unwrap();
    let agent = home.agent().await;
    // Its output is a pipe of its own process, which no other test's child has a copy of.
    let mut claude = Command::new(std::env::current_exe().unwrap());
    let its = "dialog_hook::claude_code_beside_a_question";
    claude
        .args(["--exact", its, "--nocapture"])
        .env(CLAUDE_CODE, &home.root)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    let mut claude = Hook(procs::spawn(&mut claude));
    agent.has("t1").await;
    claude.0.kill().unwrap();
    claude.0.wait().unwrap();
    // The dialog is open and the agent is there: only the hook itself can end this.
    until("the end of the hook", || agent.waits().is_none()).await;
    agent.stop().await;
}
