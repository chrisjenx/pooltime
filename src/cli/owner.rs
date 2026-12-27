//! Whether a command was typed by the owner at a terminal of their own, not run by a Claude Code
//! session. For the few things that only the owner decides: what the assistant may answer on, and
//! where a link goes. A session runs as the same user with the same tokens, so this stops one that
//! was talked into it by something it read, not a program written to get around it.

use std::collections::HashMap;
use std::io::IsTerminal;

/// Set by Claude Code in all that a session runs.
const SESSION_VARS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_ENTRYPOINT",
];

/// Whether this process was started by hand: at a terminal, and by no session. In doubt, no.
pub fn at_own_terminal() -> bool {
    not_the_owner().is_none()
}

/// Why this may not be the owner.
fn not_the_owner() -> Option<String> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Some("this is no terminal".into());
    }
    if let Some(v) = SESSION_VARS.iter().find(|v| std::env::var_os(v).is_some()) {
        return Some(format!(
            "{v} is set, as in a Claude Code session or a terminal that was opened from one"
        ));
    }
    match processes() {
        None => Some("the processes above this one could not be read".into()),
        Some(ps) if under_a_session(std::process::id(), &ps) => {
            Some("a Claude Code session or a fleet agent runs it".into())
        }
        Some(_) => None,
    }
}

/// An error that says how the owner does `what`, unless this is them.
pub fn only_at_own_terminal(what: &str) -> anyhow::Result<()> {
    match not_the_owner() {
        None => Ok(()),
        Some(why) => anyhow::bail!(
            "only the owner can {what}, at a terminal of their own ({why}): not from inside a \
             session, nor through `pooltime ssh`"
        ),
    }
}

/// Every process of this machine, as `ps` prints it: its id, its parent's, and its command line.
fn processes() -> Option<String> {
    let out = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=", "-o", "ppid=", "-o", "command="])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Whether one of the processes above `pid` is Claude Code, or a fleet agent (a shell over fleet
/// ssh). Also where `pid` is not among them.
fn under_a_session(pid: u32, ps: &str) -> bool {
    let mut all: HashMap<u32, (u32, &str)> = HashMap::new();
    for l in ps.lines() {
        let Some((id, rest)) = l.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some((parent, command)) = rest.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        if let (Ok(id), Ok(parent)) = (id.parse(), parent.parse()) {
            all.insert(id, (parent, command.trim()));
        }
    }
    let Some((mut at, _)) = all.get(&pid) else {
        return true;
    };
    // A parent that is not listed ends it; no line is longer than all there are.
    for _ in 0..all.len() {
        let Some((parent, command)) = all.get(&at) else {
            return false;
        };
        if runs_sessions(command) {
            return true;
        }
        at = *parent;
    }
    false
}

fn runs_sessions(command: &str) -> bool {
    let mut words = command.split_whitespace();
    let program = words.next().unwrap_or_default();
    let next = words.next().unwrap_or_default();
    let base = program.rsplit('/').next().unwrap_or(program);
    // A path that only is an argument says nothing: an editor may have that folder open.
    let runs = |p: &str| p.contains("/claude/versions/") || p.contains("/claude-code/");
    base == "claude"
        || runs(program)
        || (matches!(base, "node" | "bun" | "deno") && runs(next))
        || (base == "pooltime" && next == "agent")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_session_runs_is_never_the_owners() {
        let shell = |above: &str| {
            format!("    1     0 /sbin/launchd\n  50     1 {above}\n  60    50 /bin/zsh -c x\n  70  60 pooltime view\n")
        };
        for (above, session) in [
            ("/Applications/Terminal.app/Contents/MacOS/Terminal", false),
            ("tmux new -s claude", false),
            ("vim notes/claude.md", false),
            ("pooltime view", false),
            ("code /home/user/git/claude-code/", false),
            ("tmux new -c /home/user/git/claude-code/x", false),
            ("claude --bg", true),
            ("/home/user/.local/bin/claude attach 12", true),
            (
                "/home/user/.local/share/claude/versions/2.1.355 --resume",
                true,
            ),
            (
                "node /opt/lib/node_modules/@anthropic-ai/claude-code/cli.js",
                true,
            ),
            ("/opt/bin/pooltime agent run", true),
        ] {
            assert_eq!(under_a_session(70, &shell(above)), session, "{above}");
        }
        assert!(under_a_session(99, &shell("zsh")), "not known");
        assert!(under_a_session(70, ""), "nothing is known");
        // Two that name each other end too.
        assert!(!under_a_session(5, "5 6 a\n6 5 b\n"));
    }
}
