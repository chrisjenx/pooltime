//! `pooltime agent dialog-hook`: what Claude Code runs beside an open question dialog (the
//! pooltime plugin's `PermissionRequest` hook). It hands its input to this machine's agent and
//! waits for the owner's answers from there ([`crate::fleet::agent::dialogs`]).
//!
//! Whatever goes wrong, it ends with no output and no error: the dialog is then as it is without
//! pooltime. (An error would show in the session's row, and some exit codes refuse the dialog.)

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use crate::fleet::agent::dialogs::{socket, Hello, MAX_LINE};
use crate::fleet::dialog::{self, Given};

/// How often a waiting hook looks whether Claude Code is still there. It is started through a
/// shell, and a signal to that may not reach it.
const LOOK: Duration = Duration::from_secs(1);

/// The hook. Always succeeds.
pub fn run(home: &Path) -> i32 {
    let parent = parent();
    let input = std::io::stdin().lock();
    if let Some(out) = answer(input, &socket(&home.join("fleet")), || {
        parent != self::parent()
    }) {
        let mut to = std::io::stdout().lock();
        let _ = to.write_all(out.as_bytes()).and_then(|()| to.flush());
    }
    0
}

fn parent() -> i32 {
    // SAFETY: getppid has no preconditions and cannot fail.
    unsafe { libc::getppid() }
}

/// What to print: the dialog's answer, once the agent at `socket` has one. `None` when there is
/// none to be had, or what called this is gone (`left`).
fn answer(input: impl Read, socket: &Path, left: impl Fn() -> bool) -> Option<String> {
    // No agent, or one that doesn't listen: nothing to read the input for.
    let mut conn = UnixStream::connect(socket).ok()?;
    let mut text = String::new();
    input.take(MAX_LINE).read_to_string(&mut text).ok()?;
    let hook: serde_json::Value = serde_json::from_str(&text).ok()?;
    let mut line = serde_json::to_vec(&Hello { hook: hook.clone() }).ok()?;
    line.push(b'\n');
    conn.set_write_timeout(Some(LOOK)).ok()?;
    conn.write_all(&line).ok()?;
    conn.set_read_timeout(Some(LOOK)).ok()?;
    let mut said = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => said.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if left() {
                    return None;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
        if said.len() as u64 > MAX_LINE {
            return None;
        }
    }
    // Whole, or not at all.
    let line = said.strip_suffix(b"\n")?;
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
        let out = answer(input.as_bytes(), &path, || false);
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
            answer(input().as_bytes(), &d.path().join("none"), || false),
            None
        );
    }

    #[test]
    fn it_ends_when_what_called_it_is_gone() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s");
        let _l = UnixListener::bind(&path).unwrap();
        let at = std::time::Instant::now();
        assert_eq!(answer(input().as_bytes(), &path, || true), None);
        assert!(at.elapsed() < Duration::from_secs(5));
    }
}
