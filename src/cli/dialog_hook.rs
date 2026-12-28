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

use crate::fleet::agent::dialogs::{socket, Hello, MAX_LINE};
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
    if tool == Some(own_worktree::TOOL) {
        let project = std::env::var_os("CLAUDE_PROJECT_DIR");
        let yes = own_worktree::answer(&hook, fleet_dir, project);
        if yes.is_some() {
            return yes;
        }
    }
    // Claude Code may show the prompt only once this is done: no wait for one nothing can answer.
    if tool != Some(dialog::TOOL) && prompt::call(&hook).is_none() {
        return None;
    }
    answer(text.as_bytes(), &socket(fleet_dir), there)
}

/// What to print: the dialog's answer, once the agent at `socket` has one. `None` when there is
/// none to be had. Says when the agent is `there` and has the input.
fn answer(input: impl Read, socket: &Path, there: &AtomicBool) -> Option<String> {
    // No agent, or one that doesn't listen: nothing to read the input for.
    let mut conn = UnixStream::connect(socket).ok()?;
    let mut text = String::new();
    input.take(MAX_LINE).read_to_string(&mut text).ok()?;
    let hook: serde_json::Value = serde_json::from_str(&text).ok()?;
    let mut line = serde_json::to_vec(&Hello { hook: hook.clone() }).ok()?;
    line.push(b'\n');
    conn.write_all(&line).ok()?;
    there.store(true, Ordering::Relaxed);
    let mut said = Vec::new();
    conn.take(MAX_LINE).read_to_end(&mut said).ok()?;
    // Whole, or not at all.
    let line = said.strip_suffix(b"\n")?;
    if prompt::call(&hook).is_some() {
        let verdict: Verdict = serde_json::from_slice(line).ok()?;
        return Some(prompt::output(&hook, &verdict)?.to_string());
    }
    let given: Given = serde_json::from_slice(line).ok()?;
    Some(dialog::output(hook.get("tool_input")?, &given)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn a_verdict_is_printed_for_the_very_call_it_is_for() {
        let own = prompt::digest(&bash()).unwrap();
        let said = |allow: bool, digest: &str| -> &'static str {
            let line = json!({"allow": allow, "digest": digest});
            Box::leak(format!("{line}\n").into_boxed_str())
        };
        let printed = |reply| against(reply, &bash().to_string()).0;
        for (allow, behavior) in [(true, "allow"), (false, "deny")] {
            let out: Value = serde_json::from_str(&printed(said(allow, &own)).unwrap()).unwrap();
            let decision = &out["hookSpecificOutput"]["decision"];
            assert_eq!(decision["behavior"], behavior);
        }
        for reply in [
            said(true, "another"),
            "{\"allow\":true}\n",
            "{\"answers\":{\"Which color?\":\"Red\"}}\n",
            "true\n",
            "",
        ] {
            assert_eq!(printed(reply), None, "{reply}");
        }
        // Cut short.
        assert_eq!(printed(said(true, &own).trim_end()), None);
    }

    /// The agent is asked about nothing that it can't answer, which would only hold the prompt up.
    #[test]
    fn what_nothing_can_answer_never_reaches_the_agent() {
        let d = tempfile::tempdir().unwrap();
        let l = UnixListener::bind(socket(d.path())).unwrap();
        l.set_nonblocking(true).unwrap();
        let with = |k: &str, v: Value| {
            let mut hook = bash();
            hook[k] = v;
            hook.to_string()
        };
        for input in [
            String::new(),
            "{".into(),
            "{\"tool_name\": \"EnterWorktree\",".into(),
            with("tool_name", json!("ExitPlanMode")),
            with("permission_mode", json!("dontAsk")),
            with("hook_event_name", json!("PreToolUse")),
            with("tool_input", Value::Null),
        ] {
            let there = AtomicBool::default();
            assert_eq!(respond(input.as_bytes(), d.path(), &there), None, "{input}");
            assert!(l.accept().is_err(), "{input}");
        }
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
