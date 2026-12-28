//! `pooltime agent dialog-hook`: what Claude Code runs beside an open question dialog (the
//! pooltime plugin's `PermissionRequest` hook). It hands its input to this machine's agent and
//! waits for the owner's answers from there ([`crate::fleet::agent::dialogs`]). Beside the prompt to
//! enter a worktree it answers itself, without the agent: yes, where that is turned on and the
//! worktree is the project's own ([`own_worktree`]).
//!
//! With `--prompts` it is the hook beside any permission prompt, and waits for Allow or Deny from the
//! agent ([`crate::fleet::agent::prompts`]). The plugin is updated by itself and may be newer than the
//! pooltime it finds: one that knows no Allow and Deny refuses the flag, and the prompt is as ever.
//!
//! Whatever goes wrong, it ends with no output and no error: the dialog is then as it is without
//! pooltime. (An error would show in the session's row, and some exit codes refuse the dialog.)

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::fleet::agent::config::AgentConfig;
use crate::fleet::agent::dialogs::{own_socket, Hello, MAX_LINE, PRINTS, SILENT};
use crate::fleet::agent::own_worktree;
use crate::fleet::dialog::{self, Given};
use crate::fleet::prompt::{self, Verdict};

/// How often it looks whether Claude Code is still there. It is started through a shell, and a
/// signal to that may not reach it.
const LOOK: Duration = Duration::from_secs(1);
/// How long it may take to read its input and hand it to the agent.
const REACH: Duration = Duration::from_secs(10);

/// When the hook ends if nothing more was heard. `None` once the owner may take their time.
#[derive(Default)]
struct Limit(Mutex<Option<Instant>>);

impl Limit {
    fn set(&self, to: Option<Instant>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = to;
    }

    fn over(&self) -> bool {
        let at = *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        at.is_some_and(|at| Instant::now() >= at)
    }
}

/// What to print, and who is told first that it is.
struct Out {
    text: String,
    tell: Option<UnixStream>,
}

impl Out {
    /// The text once that was told. An agent that is gone by now, or gave up on this hook, won't say
    /// that the answer was used, so it isn't.
    fn told(self) -> Option<String> {
        if let Some(mut agent) = self.tell {
            agent.write_all(PRINTS.as_bytes()).ok()?;
        }
        Some(self.text)
    }
}

/// The hook. Always succeeds. `prompts`: the one beside permission prompts.
pub fn run(home: &Path, prompts: bool) -> i32 {
    let (parent, fleet) = (parent(), home.join("fleet"));
    let left = move || parent != self::parent();
    let ask = move |limit: &Limit| {
        let input = std::io::stdin().lock();
        match prompts {
            true => allowed(input, &fleet, limit),
            false => respond(input, &fleet, limit).map(|text| Out { text, tell: None }),
        }
    };
    if let Some(out) = watched(ask, left, LOOK, REACH).and_then(Out::told) {
        let mut to = std::io::stdout().lock();
        let _ = to.write_all(out.as_bytes()).and_then(|()| to.flush());
    }
    0
}

fn parent() -> i32 {
    // SAFETY: getppid has no preconditions and cannot fail.
    unsafe { libc::getppid() }
}

/// What `ask` comes back with. `None` once what called this is gone (`left`), or when the limit is
/// over: `reach` from now, unless `ask` sets another. It is on a thread of its own, which ends with
/// this process: reading the input, a file or the socket can each block for good.
fn watched<T: Send + 'static>(
    ask: impl FnOnce(&Limit) -> Option<T> + Send + 'static,
    left: impl Fn() -> bool,
    look: Duration,
    reach: Duration,
) -> Option<T> {
    let limit = Arc::new(Limit::default());
    limit.set(Some(Instant::now() + reach));
    let (say, said) = mpsc::channel();
    let at = limit.clone();
    let asking = std::thread::Builder::new().spawn(move || say.send(ask(&at)));
    asking.ok()?;
    loop {
        match said.recv_timeout(look) {
            Ok(out) => return out,
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if left() || limit.over() {
            return None;
        }
    }
}

/// The hook's input, as it came and as it reads.
fn read(input: impl Read) -> Option<(String, serde_json::Value)> {
    let mut text = String::new();
    input.take(MAX_LINE).read_to_string(&mut text).ok()?;
    let hook = serde_json::from_str(&text).ok()?;
    Some((text, hook))
}

/// What to print beside a question dialog, or the prompt to enter a worktree.
fn respond(input: impl Read, fleet_dir: &Path, limit: &Limit) -> Option<String> {
    let (text, hook) = read(input)?;
    match hook.get("tool_name")?.as_str()? {
        dialog::TOOL => answer(&hook, &own_socket(fleet_dir)?, limit),
        // A yes may come of it: it has to be clear to what.
        own_worktree::TOOL if prompt::plain(&text) => {
            own_worktree::answer(&hook, fleet_dir, project())
        }
        _ => None,
    }
}

/// Where the session was started.
fn project() -> Option<OsString> {
    std::env::var_os("CLAUDE_PROJECT_DIR")
}

/// Whether the agent is to be asked about this permission prompt: not where the hook that is there
/// for worktrees alone says yes.
fn for_agent(hook: &serde_json::Value, fleet_dir: &Path, project: Option<OsString>) -> bool {
    hook["tool_name"] != own_worktree::TOOL
        || own_worktree::answer(hook, fleet_dir, project).is_none()
}

/// What to print: the dialog's answer, once the agent at `socket` has one. `None` when there is
/// none to be had. There is no limit once the agent has the input: the dialog can be used meanwhile.
fn answer(hook: &serde_json::Value, socket: &Path, limit: &Limit) -> Option<String> {
    // No agent, or one that doesn't listen.
    let mut conn = UnixStream::connect(socket).ok()?;
    hand_over(&mut conn, hook, false)?;
    limit.set(None);
    let mut said = Vec::new();
    conn.take(MAX_LINE).read_to_end(&mut said).ok()?;
    // Whole, or not at all.
    let given: Given = serde_json::from_slice(said.strip_suffix(b"\n")?).ok()?;
    Some(dialog::output(hook.get("tool_input")?, &given)?.to_string())
}

/// What to print beside a permission prompt: to allow or deny the call, once the agent says so. The
/// prompt may be hidden until this is done, so there is no wait for one that nothing can answer or
/// where that is off, whatever listens at the socket. And the agent has to say again and again that
/// it is there, or the limit is over: a connection alone doesn't tell, the system makes that for an
/// agent that hangs.
fn allowed(input: impl Read, fleet_dir: &Path, limit: &Limit) -> Option<Out> {
    let (text, hook) = read(input)?;
    let on = || AgentConfig::load(fleet_dir).is_ok_and(|c| c.prompts.answers);
    prompt::call(&hook)?;
    if !prompt::plain(&text) || !on() || !for_agent(&hook, fleet_dir, project()) {
        return None;
    }
    let mut conn = UnixStream::connect(own_socket(fleet_dir)?).ok()?;
    hand_over(&mut conn, &hook, true)?;
    let agent = conn.try_clone().ok()?;
    let mut said = BufReader::new(conn.take(MAX_LINE));
    loop {
        let mut line = String::new();
        said.read_line(&mut line).ok()?;
        // Whole, or not at all.
        let line = line.strip_suffix('\n')?;
        // It may have been turned off since.
        if !on() {
            return None;
        }
        if !line.is_empty() {
            let verdict: Verdict = serde_json::from_str(line).ok()?;
            return Some(Out {
                text: prompt::output(&hook, &verdict)?.to_string(),
                tell: Some(agent),
            });
        }
        limit.set(Some(Instant::now() + SILENT));
    }
}

/// `says`: this will say [`PRINTS`].
fn hand_over(conn: &mut UnixStream, hook: &serde_json::Value, says: bool) -> Option<()> {
    let hook = hook.clone();
    let mut line = serde_json::to_vec(&Hello { hook, says }).ok()?;
    line.push(b'\n');
    conn.write_all(&line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::dialogs::socket;
    use serde_json::{json, Value};
    use std::os::unix::net::UnixListener;

    fn input() -> String {
        json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [
            {"question": "Which color?", "options": [{"label": "Red"}]}]}})
        .to_string()
    }

    /// An agent that reads the hook's line and says `reply`.
    fn against(reply: &'static str, input: &str) -> (Option<String>, Option<Value>) {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s");
        let l = UnixListener::bind(&path).unwrap();
        let agent = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            BufReader::new(c.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let _ = c.write_all(reply.as_bytes());
            serde_json::from_str(&line).ok()
        });
        let hook = serde_json::from_str(input).unwrap();
        let out = answer(&hook, &path, &Limit::default());
        (out, agent.join().unwrap())
    }

    #[test]
    fn it_prints_the_agents_answer_and_nothing_else() {
        let (out, heard) = against("{\"answers\":{\"Which color?\":\"Red\"}}\n", &input());
        let out: Value = serde_json::from_str(&out.unwrap()).unwrap();
        let updated = &out["hookSpecificOutput"]["decision"]["updatedInput"];
        assert_eq!(updated["answers"], json!({"Which color?": "Red"}));
        assert_eq!(updated["questions"][0]["options"][0]["label"], "Red");
        assert_eq!(heard.unwrap()["hook"]["tool_name"], "AskUserQuestion");
    }

    #[test]
    fn anything_unexpected_prints_nothing() {
        for reply in [
            "",
            "\n",
            "nonsense\n",
            "{\"answers\":{\"Which color?\":\"Red\"}}", // cut short
            "{\"answers\":{\"Which color?\":1}}\n",
            "{\"answers\":{\"Another?\":\"Red\"}}\n",
            "{\"error\":\"no\"}\n",
        ] {
            assert_eq!(against(reply, &input()).0, None, "{reply}");
        }
        // No agent there.
        let d = tempfile::tempdir().unwrap();
        let hook = serde_json::from_str(&input()).unwrap();
        let none = d.path().join("none");
        assert_eq!(answer(&hook, &none, &Limit::default()), None);
    }

    fn bash() -> Value {
        json!({"session_id": "s", "cwd": "/w", "permission_mode": "default",
            "hook_event_name": "PermissionRequest", "tool_name": "Bash",
            "tool_input": {"command": "git push"}})
    }

    /// A fleet folder whose agent has these settings, and a listener at its socket.
    fn fleet(prompts: &str) -> (tempfile::TempDir, UnixListener) {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let own = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(d.path(), own).unwrap();
        let toml = format!(
            "server = \"https://fleet.example\"\ntoken = \"t\"\nmachine = \"m\"\n\
             cert = \"cert.pem\"\n{prompts}\n"
        );
        std::fs::write(AgentConfig::path(d.path()), toml).unwrap();
        let l = UnixListener::bind(socket(d.path())).unwrap();
        (d, l)
    }

    const ON: &str = "[prompts]\nanswers = true";

    /// The agent has no more to say, and hears the hook out.
    fn hear(mut c: UnixStream) {
        // An error where the hook is gone already.
        let _ = c.shutdown(std::net::Shutdown::Write);
        let _ = c.read_to_end(&mut Vec::new());
    }

    /// What the hook prints for `input`, whose agent does `then` once it has the input.
    fn beside(input: &str, then: impl FnOnce(&mut UnixStream) + Send + 'static) -> Option<String> {
        let (d, l) = fleet(ON);
        let agent = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            let mut from = BufReader::new(c.try_clone().unwrap());
            from.read_line(&mut line).unwrap();
            then(&mut c);
            hear(c);
        });
        let out = ends(input, d.path()).expect("it ends");
        agent.join().unwrap();
        out
    }

    fn verdict(allow: bool, digest: &str) -> String {
        format!("{}\n", json!({"allow": allow, "digest": digest}))
    }

    #[test]
    fn a_verdict_is_printed_for_the_very_call_it_is_for() {
        let own = prompt::digest(&bash()).unwrap();
        let printed = |reply: String| {
            beside(&bash().to_string(), move |c| {
                let _ = c.write_all(reply.as_bytes());
            })
        };
        for (allow, behavior) in [(true, "allow"), (false, "deny")] {
            for beats in ["", "\n", "\n\n\n"] {
                let out = printed(format!("{beats}{}", verdict(allow, &own))).unwrap();
                let out: Value = serde_json::from_str(&out).unwrap();
                let decision = &out["hookSpecificOutput"]["decision"];
                assert_eq!(decision["behavior"], behavior);
            }
        }
        for reply in [
            verdict(true, "another"),
            "{\"allow\":true}\n".into(),
            "{\"answers\":{\"Which color?\":\"Red\"}}\n".into(),
            "true\n".into(),
            "\n".into(),
            String::new(),
            // Cut short, and one after a line that is none.
            verdict(true, &own).trim_end().into(),
            format!("\n{}", verdict(true, &own).trim_end()),
            format!("no\n{}", verdict(true, &own)),
        ] {
            assert_eq!(printed(reply.clone()), None, "{reply:.60}");
        }
    }

    /// The agent is asked about nothing that it can't answer, which would only hold the prompt up.
    #[test]
    fn what_nothing_can_answer_never_reaches_the_agent() {
        let (d, l) = fleet(ON);
        l.set_nonblocking(true).unwrap();
        let with = |k: &str, v: Value| {
            let mut hook = bash();
            hook[k] = v;
            hook.to_string()
        };
        let calls = |input: &str| {
            bash()
                .to_string()
                .replace("{\"command\":\"git push\"}", input)
        };
        for input in [
            String::new(),
            "{".into(),
            "{}".into(),
            "[]".into(),
            "{\"tool_name\": \"EnterWorktree\",".into(),
            input(),
            with("tool_name", json!("AskUserQuestion")),
            with("tool_name", json!("ExitPlanMode")),
            with("permission_mode", json!("dontAsk")),
            with("hook_event_name", json!("PreToolUse")),
            with("tool_input", Value::Null),
            // Not the same to everybody.
            calls(r#"{"command": "ls", "command": "rm"}"#),
            calls(r#"{"a": {"$serde_json::private::RawValue": "1"}}"#),
            calls(r#"{"a": {"\u0024serde_json::private::Number": "1"}}"#),
        ] {
            assert_eq!(ends(&input, d.path()), Ok(None), "{input}");
            assert!(l.accept().is_err(), "{input}");
        }
        let one = calls(r#"{"a": 1}"#);
        let digest = prompt::digest(&serde_json::from_str(&one).unwrap()).unwrap();
        let out = beside(&one, move |c| {
            let _ = c.write_all(verdict(true, &digest).as_bytes());
        });
        assert!(out.is_some(), "any other does");
        // Without the flag, as an older plugin has it, it is for dialogs and worktrees alone.
        for input in ["", "{", "[]", "{}", &bash().to_string()] {
            let (text, at) = (input.to_owned(), d.path().to_owned());
            let ask = move |l: &Limit| respond(text.as_bytes(), &at, l);
            assert_eq!(watching(ask, false, LONG), Ok(None), "{input}");
            assert!(l.accept().is_err(), "{input}");
        }
    }

    /// Of the two hooks beside the prompt to enter a worktree one answers, never both.
    #[test]
    fn a_worktree_of_the_projects_own_is_left_to_the_hook_for_that() {
        let git = |dir: &Path, args: &[&str]| {
            let mut c = std::process::Command::new("git");
            for (k, _) in std::env::vars_os() {
                if k.to_string_lossy().starts_with("GIT_") {
                    c.env_remove(k);
                }
            }
            c.env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap());
            c.arg("-C").arg(dir);
            c.args(["-c", "user.name=T", "-c", "user.email=user@example.com"]);
            assert!(c.args(args).output().unwrap().status.success(), "{args:?}");
        };
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().canonicalize().unwrap().join("shop");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let own = repo.join(".claude/worktrees/own");
        let at = own.to_str().unwrap();
        git(&repo, &["worktree", "add", "-q", "--detach", at]);
        let mut hook = bash();
        hook["cwd"] = json!(repo);
        hook["tool_name"] = json!("EnterWorktree");
        hook["tool_input"] = json!({"path": own});
        let project = Some(repo.into_os_string());
        for (worktrees, comes) in [(true, false), (false, true)] {
            let (d, l) = fleet(&format!("{ON}\nown_worktrees = {worktrees}"));
            l.set_nonblocking(true).unwrap();
            let yes = own_worktree::answer(&hook, d.path(), project.clone());
            assert_eq!(yes.is_some(), worktrees);
            assert_eq!(for_agent(&hook, d.path(), project.clone()), comes);
        }
    }

    /// Turned off while the hook waits: nothing is printed any more, and it goes.
    #[test]
    fn switching_it_off_counts_at_once() {
        let own = prompt::digest(&bash()).unwrap();
        for word in ["\n".to_owned(), verdict(true, &own), verdict(false, &own)] {
            let (d, l) = fleet(ON);
            let toml = AgentConfig::path(d.path());
            let agent = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                BufReader::new(c.try_clone().unwrap())
                    .read_line(&mut String::new())
                    .unwrap();
                c.write_all(b"\n").unwrap();
                let on = std::fs::read_to_string(&toml).unwrap();
                std::fs::write(&toml, on.replace("true", "false")).unwrap();
                // It is well, until the hook is gone, which may be by now.
                while c.write_all(word.as_bytes()).is_ok() {
                    std::thread::sleep(SILENT / 8);
                }
            });
            assert_eq!(ends(&bash().to_string(), d.path()), Ok(None));
            agent.join().unwrap();
        }
    }

    /// Off is off, whatever listens there and says yes.
    #[test]
    fn where_it_is_off_the_prompt_is_as_it_is_without_pooltime() {
        for prompts in [
            "",
            "[prompts]\nown_worktrees = true",
            "[prompts]\nanswers = false",
            "[prompts]\nanswers = \"yes\"",
            "[prompts",
        ] {
            let (d, l) = fleet(prompts);
            l.set_nonblocking(true).unwrap();
            let input = bash().to_string();
            assert_eq!(ends(&input, d.path()), Ok(None), "{prompts}");
            assert!(l.accept().is_err(), "it isn't even asked: {prompts}");
        }
        let (d, l) = fleet(ON);
        std::fs::remove_file(AgentConfig::path(d.path())).unwrap();
        l.set_nonblocking(true).unwrap();
        let input = bash().to_string();
        assert_eq!(ends(&input, d.path()), Ok(None));
        assert!(l.accept().is_err(), "no settings");
    }

    /// The system takes the connection and the input for it, and the prompt may be hidden.
    #[test]
    fn an_agent_that_hangs_holds_no_prompt_up() {
        let own = prompt::digest(&bash()).unwrap();
        let ends = |d: &Path, reach: Duration| {
            let d = d.to_owned();
            let ask = move |l: &Limit| text(bash().to_string().as_bytes(), &d, l);
            watching(ask, false, reach)
        };
        // It never takes the connection.
        let (d, _l) = fleet(ON);
        assert_eq!(ends(d.path(), SHORT), Ok(None));
        // It takes it, and hangs before its first word, or after some: those count from then on.
        for (beats, reach) in [(0, SHORT), (3, LONG)] {
            let (d, l) = fleet(ON);
            let (done, wait) = mpsc::channel::<()>();
            let agent = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                for _ in 0..beats {
                    c.write_all(b"\n").unwrap();
                }
                let _ = wait.recv();
            });
            assert_eq!(ends(d.path(), reach), Ok(None), "after {beats}");
            drop(done);
            agent.join().unwrap();
        }
        // One that is only slow has the time it needs.
        let (d, l) = fleet(ON);
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            for _ in 0..8 {
                std::thread::sleep(SILENT / 4);
                c.write_all(b"\n").unwrap();
            }
            c.write_all(verdict(true, &own).as_bytes()).unwrap();
            hear(c);
        });
        let out = ends(d.path(), SILENT).unwrap();
        assert!(out.expect("its answer").contains("allow"));
    }

    /// A look at the settings that never ends is no reason to wait either.
    #[test]
    fn settings_that_cant_be_read_any_more_hold_no_prompt_up() {
        let (d, l) = fleet(ON);
        let toml = AgentConfig::path(d.path());
        let agent = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            // To open it waits for somebody who writes.
            std::fs::remove_file(&toml).unwrap();
            let path = std::ffi::CString::new(toml.to_str().unwrap()).unwrap();
            // SAFETY: a valid path that ends in a zero.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
            // The agent is well.
            while c.write_all(b"\n").is_ok() {
                std::thread::sleep(SILENT / 8);
                if !toml.exists() {
                    return;
                }
            }
        });
        let at = d.path().to_owned();
        let ask = move |l: &Limit| text(bash().to_string().as_bytes(), &at, l);
        assert_eq!(watching(ask, false, SILENT), Ok(None));
        std::fs::remove_file(AgentConfig::path(d.path())).unwrap();
        agent.join().unwrap();
    }

    #[test]
    fn a_socket_that_another_user_could_have_put_there_is_not_asked() {
        use std::os::unix::fs::PermissionsExt;
        let open = |d: &Path| {
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        for input in [bash().to_string(), input()] {
            let (d, l) = fleet(ON);
            l.set_nonblocking(true).unwrap();
            let inner = d.path().join("fleet");
            std::fs::create_dir(&inner).unwrap();
            for f in ["agent.toml", "hook.sock"] {
                std::fs::rename(d.path().join(f), inner.join(f)).unwrap();
            }
            open(&inner);
            assert!(own_socket(&inner).is_some(), "the folder around it is ours");
            open(d.path());
            assert_eq!(own_socket(&inner), None);
            let dialog = input.contains("AskUser");
            let (said, at) = (input.clone(), inner.clone());
            let ask = move |l: &Limit| match dialog {
                true => respond(said.as_bytes(), &at, l),
                false => text(said.as_bytes(), &at, l),
            };
            assert_eq!(watching(ask, false, LONG), Ok(None));
            assert!(l.accept().is_err(), "{input}");
        }
        let d = tempfile::tempdir().unwrap();
        std::fs::write(socket(d.path()), "").unwrap();
        assert_eq!(own_socket(d.path()), None, "no socket");
    }

    /// [`watched`] over `ask`, or "still there" long after it should have ended.
    fn watching(
        ask: impl FnOnce(&Limit) -> Option<String> + Send + 'static,
        left: bool,
        reach: Duration,
    ) -> Result<Option<String>, &'static str> {
        let (say, said) = mpsc::channel();
        std::thread::spawn(move || {
            let look = Duration::from_millis(10);
            say.send(watched(ask, || left, look, reach))
        });
        said.recv_timeout(Duration::from_secs(5))
            .map_err(|_| "still there")
    }

    /// [`allowed`], once it said that it prints it.
    fn text(input: impl Read, fleet_dir: &Path, limit: &Limit) -> Option<String> {
        allowed(input, fleet_dir, limit).and_then(Out::told)
    }

    /// The agent hears that its answer is used, and first: else the owner would be told something else
    /// than what happens.
    #[test]
    fn an_answer_is_printed_only_once_the_agent_knows() {
        let own = prompt::digest(&bash()).unwrap();
        for (digest, off, stays) in [
            (own.as_str(), false, true),
            (own.as_str(), false, false),
            (own.as_str(), true, true),
            ("another", false, true),
        ] {
            let (d, l) = fleet(ON);
            let toml = AgentConfig::path(d.path());
            let word = verdict(true, digest);
            let agent = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                let mut from = BufReader::new(c.try_clone().unwrap());
                let mut said = String::new();
                from.read_line(&mut said).unwrap();
                if off {
                    std::fs::write(&toml, "").unwrap();
                }
                c.write_all(word.as_bytes()).unwrap();
                said.clear();
                if stays {
                    from.read_line(&mut said).unwrap();
                }
                said
            });
            let input = bash().to_string();
            let out = allowed(input.as_bytes(), d.path(), &Limit::default());
            if stays {
                let used = digest == own && !off;
                assert_eq!(out.and_then(Out::told).is_some(), used);
                assert_eq!(agent.join().unwrap(), if used { PRINTS } else { "" });
            } else {
                agent.join().unwrap();
                assert_eq!(out.expect("an answer").told(), None, "it is gone");
            }
        }
    }

    /// What the hook beside a permission prompt prints for `input`, soon.
    fn ends(input: &str, fleet: &Path) -> Result<Option<String>, &'static str> {
        let (input, fleet) = (input.to_owned(), fleet.to_owned());
        let ask = move |l: &Limit| text(input.as_bytes(), &fleet, l);
        watching(ask, false, LONG)
    }

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(100);

    #[test]
    fn it_ends_when_what_called_it_is_gone_or_nothing_is_reached() {
        // The listener takes connections and says nothing.
        let (d, _l) = fleet(ON);
        let waits = {
            let at = d.path().to_owned();
            move |l: &Limit| respond(input().as_bytes(), &at, l)
        };
        assert_eq!(watching(waits, true, LONG), Ok(None), "gone");
        // The input never ends.
        let (stdin, _open) = UnixStream::pair().unwrap();
        for ask in [respond, text] {
            for (left, reach) in [(false, SHORT), (true, LONG)] {
                let (stdin, at) = (stdin.try_clone().unwrap(), d.path().to_owned());
                let reads = move |l: &Limit| ask(stdin, &at, l);
                assert_eq!(watching(reads, left, reach), Ok(None), "no input");
            }
        }
    }

    /// Once the agent has the input the owner may take their time: a dialog can be used meanwhile.
    #[test]
    fn there_is_no_limit_beside_a_dialog_once_the_agent_has_it() {
        const REACHED: Duration = Duration::from_secs(1);
        let (d, l) = fleet("");
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            let mut from = BufReader::new(c.try_clone().unwrap());
            from.read_line(&mut line).unwrap();
            std::thread::sleep(REACHED * 2);
            let _ = c.write_all(b"{\"answers\":{\"Which color?\":\"Red\"}}\n");
        });
        let at = d.path().to_owned();
        let ask = move |l: &Limit| respond(input().as_bytes(), &at, l);
        let out = watching(ask, false, REACHED).expect("it ends");
        assert!(out.expect("the answer it waited for").contains("Red"));
    }
}
