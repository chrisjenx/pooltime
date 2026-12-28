//! `pooltime agent dialog-hook`: what Claude Code runs beside an open question dialog (the
//! pooltime plugin's `PermissionRequest` hook). It hands its input to this machine's agent and
//! waits for the owner's answers from there ([`crate::fleet::agent::dialogs`]). So it does beside a
//! permission prompt, for Allow or Deny ([`crate::fleet::agent::prompts`]). One to enter a worktree it
//! first answers itself, without the agent: yes, where that is turned on and the worktree is the
//! project's own ([`own_worktree`]).
//!
//! Whatever goes wrong, it ends with no output and no error: the dialog is then as it is without
//! pooltime. (An error would show in the session's row, and some exit codes refuse the dialog.)

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::fleet::agent::config::AgentConfig;
use crate::fleet::agent::dialogs::{own_socket, Hello, MAX_LINE, SILENT};
use crate::fleet::agent::own_worktree;
use crate::fleet::dialog::{self, Given};
use crate::fleet::prompt::{self, Verdict};

/// How often it looks whether Claude Code is still there. It is started through a shell, and a
/// signal to that may not reach it.
const LOOK: Duration = Duration::from_secs(1);
/// How long it may take to read its input and hand it to the agent.
const REACH: Duration = Duration::from_secs(10);

/// The hook. Always succeeds.
pub fn run(home: &Path) -> i32 {
    let (parent, fleet) = (parent(), home.join("fleet"));
    let left = move || parent != self::parent();
    let ask = move |there: &AtomicBool| respond(std::io::stdin().lock(), &fleet, there);
    if let Some(out) = watched(ask, left, LOOK, REACH) {
        let mut to = std::io::stdout().lock();
        let _ = to.write_all(out.as_bytes()).and_then(|()| to.flush());
    }
    0
}

fn parent() -> i32 {
    // SAFETY: getppid has no preconditions and cannot fail.
    unsafe { libc::getppid() }
}

/// What `ask` comes back with. `None` once what called this is gone (`left`), or when `ask` hasn't
/// said within `reach` that the agent is `there`. It is on a thread of its own, which ends with this
/// process: reading the input and connecting can each block for good.
fn watched(
    ask: impl FnOnce(&AtomicBool) -> Option<String> + Send + 'static,
    left: impl Fn() -> bool,
    look: Duration,
    reach: Duration,
) -> Option<String> {
    let (end, there) = (Instant::now() + reach, Arc::new(AtomicBool::new(false)));
    let (say, said) = mpsc::channel();
    let at = there.clone();
    let asking = std::thread::Builder::new().spawn(move || say.send(ask(&at)));
    asking.ok()?;
    loop {
        match said.recv_timeout(look) {
            Ok(out) => return out,
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if left() || (!there.load(Ordering::Relaxed) && Instant::now() >= end) {
            return None;
        }
    }
}

/// What to print for the hook's `input`, by the tool that asks.
fn respond(input: impl Read, fleet_dir: &Path, there: &AtomicBool) -> Option<String> {
    let mut text = String::new();
    input.take(MAX_LINE).read_to_string(&mut text).ok()?;
    let hook: serde_json::Value = serde_json::from_str(&text).ok()?;
    let tool = hook.get("tool_name").and_then(|t| t.as_str());
    if tool == Some(dialog::TOOL) {
        return answer(text.as_bytes(), &own_socket(fleet_dir)?, there);
    }
    // Here a yes may come of it: it has to be clear to what.
    if !prompt::plain(&text) {
        return None;
    }
    if tool == Some(own_worktree::TOOL) {
        let project = std::env::var_os("CLAUDE_PROJECT_DIR");
        let yes = own_worktree::answer(&hook, fleet_dir, project);
        if yes.is_some() {
            return yes;
        }
    }
    // Claude Code may show the prompt only once this is done: no wait for one that nothing can answer
    // or where that is off, whatever listens at the socket.
    prompt::call(&hook)?;
    if !AgentConfig::load(fleet_dir).ok()?.prompts.answers {
        return None;
    }
    allowed(&hook, &own_socket(fleet_dir)?, there)
}

/// What to print: the dialog's answer, once the agent at `socket` has one. `None` when there is
/// none to be had. Says when the agent is `there` and has the input: the dialog can be used meanwhile,
/// so that is all it takes to wait.
fn answer(input: impl Read, socket: &Path, there: &AtomicBool) -> Option<String> {
    // No agent, or one that doesn't listen: nothing to read the input for.
    let mut conn = UnixStream::connect(socket).ok()?;
    let mut text = String::new();
    input.take(MAX_LINE).read_to_string(&mut text).ok()?;
    let hook: serde_json::Value = serde_json::from_str(&text).ok()?;
    hand_over(&mut conn, &hook)?;
    there.store(true, Ordering::Relaxed);
    let mut said = Vec::new();
    conn.take(MAX_LINE).read_to_end(&mut said).ok()?;
    // Whole, or not at all.
    let given: Given = serde_json::from_slice(said.strip_suffix(b"\n")?).ok()?;
    Some(dialog::output(hook.get("tool_input")?, &given)?.to_string())
}

/// What to print to allow or deny the call, once the agent at `socket` says so. The prompt may be
/// hidden until then, so the agent has to say again and again that it is `there`. `None` once it is
/// silent for [`SILENT`]: a connection alone doesn't tell, the system makes that for an agent that
/// hangs.
fn allowed(hook: &serde_json::Value, socket: &Path, there: &AtomicBool) -> Option<String> {
    use std::io::ErrorKind::{Interrupted, TimedOut, WouldBlock};
    let mut conn = UnixStream::connect(socket).ok()?;
    // Now: macOS refuses it once the agent has closed its end, with its answer still to be read.
    conn.set_read_timeout(Some(SILENT / 10)).ok()?;
    hand_over(&mut conn, hook)?;
    let mut until = Instant::now() + SILENT;
    let (mut said, mut some) = (Vec::new(), [0; 1024]);
    loop {
        while let Some(end) = said.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = said.drain(..=end).collect();
            if end > 0 {
                let verdict: Verdict = serde_json::from_slice(&line).ok()?;
                return Some(prompt::output(hook, &verdict)?.to_string());
            }
            there.store(true, Ordering::Relaxed);
            until = Instant::now() + SILENT;
        }
        if Instant::now() >= until {
            return None;
        }
        match conn.read(&mut some) {
            Ok(n) if n > 0 && said.len() < some.len() => said.extend_from_slice(&some[..n]),
            Err(e) if [Interrupted, WouldBlock, TimedOut].contains(&e.kind()) => {}
            // It is gone, silent, or says what no agent does.
            _ => return None,
        }
    }
}

fn hand_over(conn: &mut UnixStream, hook: &serde_json::Value) -> Option<()> {
    let mut line = serde_json::to_vec(&Hello { hook: hook.clone() }).ok()?;
    line.push(b'\n');
    conn.write_all(&line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::agent::dialogs::socket;
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader};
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
        let out = answer(input.as_bytes(), &path, &AtomicBool::default());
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
        for input in ["", "{", "[]", "{}"] {
            assert_eq!(
                against("{\"answers\":{\"Which color?\":\"Red\"}}\n", input).0,
                None
            );
        }
        // No agent there.
        let d = tempfile::tempdir().unwrap();
        assert_eq!(
            answer(
                input().as_bytes(),
                &d.path().join("none"),
                &AtomicBool::default()
            ),
            None
        );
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

    /// What the hook prints for `input`, whose agent does `then` once it has the input.
    fn beside(input: &str, then: impl FnOnce(&mut UnixStream) + Send + 'static) -> Option<String> {
        let (d, l) = fleet(ON);
        let agent = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            let mut from = BufReader::new(c.try_clone().unwrap());
            from.read_line(&mut line).unwrap();
            then(&mut c);
        });
        let out = respond(input.as_bytes(), d.path(), &AtomicBool::default());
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
            // Cut short, too long, and one after a line that is none.
            verdict(true, &own).trim_end().into(),
            format!("{}{}", " ".repeat(4096), verdict(true, &own)),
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
            with("tool_name", json!("ExitPlanMode")),
            with("permission_mode", json!("dontAsk")),
            with("hook_event_name", json!("PreToolUse")),
            with("tool_input", Value::Null),
            // Not the same to everybody.
            calls(r#"{"command": "ls", "command": "rm"}"#),
            calls(r#"{"a": {"$serde_json::private::RawValue": "1"}}"#),
            calls(r#"{"a": {"\u0024serde_json::private::Number": "1"}}"#),
        ] {
            let there = AtomicBool::default();
            assert_eq!(respond(input.as_bytes(), d.path(), &there), None, "{input}");
            assert!(l.accept().is_err(), "{input}");
        }
        let one = calls(r#"{"a": 1}"#);
        let digest = prompt::digest(&serde_json::from_str(&one).unwrap()).unwrap();
        let out = beside(&one, move |c| {
            let _ = c.write_all(verdict(true, &digest).as_bytes());
        });
        assert!(out.is_some(), "any other does");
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
            let began = Instant::now();
            let out = respond(input.as_bytes(), d.path(), &AtomicBool::default());
            assert_eq!(out, None, "{prompts}");
            assert!(l.accept().is_err(), "it isn't even asked: {prompts}");
            assert!(began.elapsed() < SILENT, "{prompts}");
        }
        let (d, l) = fleet(ON);
        std::fs::remove_file(AgentConfig::path(d.path())).unwrap();
        l.set_nonblocking(true).unwrap();
        let input = bash().to_string();
        let out = respond(input.as_bytes(), d.path(), &AtomicBool::default());
        assert_eq!(out, None);
        assert!(l.accept().is_err(), "no settings");
    }

    /// The system takes the connection and the input for it, and the prompt may be hidden.
    #[test]
    fn an_agent_that_hangs_holds_no_prompt_up() {
        let own = prompt::digest(&bash()).unwrap();
        let ended = |d: tempfile::TempDir| {
            let (say, said) = mpsc::channel();
            let at = d.path().to_owned();
            std::thread::spawn(move || {
                let there = AtomicBool::default();
                let out = respond(bash().to_string().as_bytes(), &at, &there);
                say.send((out, there.load(Ordering::Relaxed)))
            });
            let (out, there) = said.recv_timeout(SILENT * 20).expect("it lets go");
            assert_eq!(out, None);
            there
        };
        // It never takes the connection.
        let (d, _l) = fleet(ON);
        assert!(!ended(d), "nobody was there");
        // It takes it, and hangs before its first word, or after some.
        for beats in [0, 3] {
            let (d, l) = fleet(ON);
            let (done, wait) = mpsc::channel::<()>();
            let agent = std::thread::spawn(move || {
                let (mut c, _) = l.accept().unwrap();
                for _ in 0..beats {
                    c.write_all(b"\n").unwrap();
                }
                let _ = wait.recv();
            });
            assert_eq!(ended(d), beats > 0);
            drop(done);
            agent.join().unwrap();
        }
        // One that is only slow has the time it needs.
        let out = beside(&bash().to_string(), move |c| {
            for _ in 0..8 {
                std::thread::sleep(SILENT / 4);
                c.write_all(b"\n").unwrap();
            }
            c.write_all(verdict(true, &own).as_bytes()).unwrap();
        });
        assert!(out.unwrap().contains("allow"));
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
            let out = respond(input.as_bytes(), &inner, &AtomicBool::default());
            assert_eq!(out, None);
            assert!(l.accept().is_err(), "{input}");
        }
        let d = tempfile::tempdir().unwrap();
        std::fs::write(socket(d.path()), "").unwrap();
        assert_eq!(own_socket(d.path()), None, "no socket");
    }

    /// [`watched`] over `ask`, or "still there" long after it should have ended.
    fn watching(
        ask: impl FnOnce(&AtomicBool) -> Option<String> + Send + 'static,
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

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(100);

    #[test]
    fn it_ends_when_what_called_it_is_gone_or_nothing_is_reached() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s");
        // Takes connections and says nothing.
        let _l = UnixListener::bind(&path).unwrap();
        let waits = {
            let path = path.clone();
            move |there: &AtomicBool| answer(input().as_bytes(), &path, there)
        };
        assert_eq!(watching(waits, true, LONG), Ok(None), "gone");
        // The input never ends.
        let (stdin, _open) = UnixStream::pair().unwrap();
        let reads = {
            let (stdin, path) = (stdin.try_clone().unwrap(), path.clone());
            move |there: &AtomicBool| answer(stdin, &path, there)
        };
        assert_eq!(watching(reads, false, SHORT), Ok(None), "no input");
        let reads = move |there: &AtomicBool| answer(stdin, &path, there);
        assert_eq!(watching(reads, true, LONG), Ok(None), "gone, no input");
    }

    /// Once the agent has the input the owner may take their time: the limit is for reaching it.
    #[test]
    fn there_is_no_limit_once_the_agent_has_it() {
        const REACHED: Duration = Duration::from_secs(1);
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s");
        let l = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut line = String::new();
            let mut from = BufReader::new(c.try_clone().unwrap());
            from.read_line(&mut line).unwrap();
            std::thread::sleep(REACHED * 2);
            let _ = c.write_all(b"{\"answers\":{\"Which color?\":\"Red\"}}\n");
        });
        let ask = move |there: &AtomicBool| answer(input().as_bytes(), &path, there);
        let out = watching(ask, false, REACHED).expect("it ends");
        assert!(out.expect("the answer it waited for").contains("Red"));
    }
}
