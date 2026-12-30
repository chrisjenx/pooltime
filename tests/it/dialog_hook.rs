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
use pooltime::fleet::agent::AgentConfig;
use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::dialog::DialogAnswer;
use pooltime::fleet::plan::Answer;
use pooltime::fleet::prompt::Verdict;
use pooltime::fleet::proto::{SessionInfo, MOVED_ON};
use serde_json::{json, Value};

use crate::support::procs;

const SID: &str = "aaaaaaaa-0000-4000-8000-000000000001";
/// Far more than anything here takes.
const LONG: Duration = Duration::from_secs(60);

/// A pooltime home whose agent serves one made-up profile, with a session in it.
struct Home {
    root: PathBuf,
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
struct Hook(Child);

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
    fn new() -> Home {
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

    fn row(&self, v: Value) {
        let mut open = std::fs::File::options();
        let mut f = (open.create(true).append(true).open(&self.transcript)).unwrap();
        writeln!(f, "{v}").unwrap();
    }

    fn agent(&self) -> Agent {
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
        Agent { profiles, task }
    }

    /// The hook as Claude Code runs it, beside the open question.
    fn hook(&self, questions: &Value) -> Hook {
        Hook(run_hook(&self.root, &self.input(questions)))
    }

    /// What Claude Code's process says of the session.
    fn status(&self, status: &str) {
        let v = json!({"pid": 7, "sessionId": SID, "status": status,
            "waitingFor": "permission prompt", "unwatched": true});
        let dir = self.root.join("claude/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("7.tmp"), v.to_string()).unwrap();
        std::fs::rename(dir.join("7.tmp"), dir.join("7.json")).unwrap();
    }

    fn input(&self, questions: &Value) -> String {
        json!({"session_id": SID, "transcript_path": self.transcript,
            "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion",
            "tool_input": {"questions": questions}})
        .to_string()
    }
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
async fn printed(mut hook: Hook) -> String {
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
    let first = home.agent();
    let hook = home.hook(&questions);
    first.has("t1").await;
    first.stop().await;
    // And once more, with none there for a while.
    let second = home.agent();
    second.has("t1").await;
    second.stop().await;
    let last = home.agent();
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
        let first = home.agent();
        let hook = Hook(run_hook(&home.root, &input.to_string()));
        until("the hook", || shows(&first) == want).await;
        first.stop().await;
        let second = home.agent();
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
        let first = home.agent();
        let command = procs::prompt_hook();
        let hook = Hook(run(&command, &home.root, &input.to_string()));
        until("the hook", || !list(&first).is_empty()).await;
        let before = list(&first).remove(0);
        first.stop().await;
        let second = home.agent();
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
    let agent = home.agent();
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
    let agent = home.agent();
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
