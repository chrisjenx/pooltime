//! Running git for the fleet: never prompts for credentials and never takes optional locks
//! (an index refresh would reset a worktree's idle clock).

use std::path::Path;
use std::process::{Command, Output, Stdio};

/// `git` with prompts and optional locks off and no stdin.
pub fn command() -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    cmd
}

/// `git -C dir args…`.
pub fn git(dir: &Path, args: &[&str]) -> std::io::Result<Output> {
    command().arg("-C").arg(dir).args(args).output()
}

/// Stdout of a successful `git -C dir args…`.
pub fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    git(dir, args)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
}
