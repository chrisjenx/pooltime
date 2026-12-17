//! Running shell scripts on the machine being onboarded: the [`Remote`] trait, and [`Ssh`], which
//! runs them with the user's own `ssh` (their config, keys and agent).

use std::io::Write;
use std::process::{Command, Stdio};

/// What a script printed and how it exited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteOutput {
    /// The script's exit status; [`SSH_FAILED`] when `ssh` itself could not connect or log in.
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl RemoteOutput {
    pub fn ok(&self) -> bool {
        self.status == 0
    }
}

/// `ssh`'s own exit status when it could not connect or authenticate.
pub const SSH_FAILED: i32 = 255;

/// A machine scripts run on.
pub trait Remote {
    /// Run the `sh` script `script` there without a terminal (never prompts), feeding it `stdin`
    /// when given (else an empty stdin). The script travels as the command line; secrets go in
    /// `stdin` only, so they never show in a process list on either side.
    fn run(&mut self, script: &str, stdin: Option<&[u8]>) -> anyhow::Result<RemoteOutput>;

    /// Run `script` on a terminal attached to the user's (`ssh -t`), for a step that asks for
    /// the remote user's password (sudo). Its output goes straight to the user. Returns its exit
    /// status.
    fn run_interactive(&mut self, script: &str) -> anyhow::Result<i32>;
}

/// The user's `ssh` to `target` (`[user@]host`, or a `Host` from their ssh config), with
/// `BatchMode`: a key or agent must log in, never a password prompt.
pub struct Ssh {
    target: String,
}

impl Ssh {
    pub fn new(target: &str) -> anyhow::Result<Ssh> {
        check_target(target)?;
        Ok(Ssh {
            target: target.to_owned(),
        })
    }

    fn command(&self, tty: bool, script: &str) -> Command {
        let mut c = Command::new("ssh");
        c.arg(if tty { "-t" } else { "-T" })
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"])
            .arg("--")
            .arg(&self.target)
            .arg(remote_command(script));
        c
    }
}

impl Remote for Ssh {
    fn run(&mut self, script: &str, stdin: Option<&[u8]>) -> anyhow::Result<RemoteOutput> {
        let mut cmd = self.command(false, script);
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("run ssh: {e} (is OpenSSH installed here?)"))?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // A script that exits early closes its stdin: not this side's error.
            let _ = pipe.write_all(data);
        }
        let out = child.wait_with_output()?;
        Ok(RemoteOutput {
            status: out.status.code().unwrap_or(SSH_FAILED),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn run_interactive(&mut self, script: &str) -> anyhow::Result<i32> {
        let status = self
            .command(true, script)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|e| anyhow::anyhow!("run ssh: {e} (is OpenSSH installed here?)"))?;
        Ok(status.code().unwrap_or(SSH_FAILED))
    }
}

/// An SSH target ssh can't mistake for an option, and that is one plain word.
pub fn check_target(target: &str) -> anyhow::Result<()> {
    if target.is_empty()
        || target.starts_with('-')
        || target
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\'' | '"' | '`' | '$'))
    {
        anyhow::bail!("{target:?} is not an SSH target (`[user@]host`)");
    }
    Ok(())
}

pub use crate::fleet::setup::sh_quote;

/// The command line `ssh` hands the remote login shell (zsh, bash, sh: all parse single quotes
/// alike): `script` run by `/bin/sh`, whatever that login shell is.
pub fn remote_command(script: &str) -> String {
    format!("/bin/sh -c {}", sh_quote(script))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_quotes_and_dollars() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
        assert_eq!(
            remote_command("echo \"$HOME\" 'x'"),
            r#"/bin/sh -c 'echo "$HOME" '\''x'\'''"#
        );
        // The quoted text really comes back out of a shell unchanged.
        let tricky = "echo 'a' \"$b\" `c` \\ d";
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf %s {}", sh_quote(tricky)))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), tricky);
    }

    #[test]
    fn targets_that_look_like_options_or_words_are_refused() {
        assert!(check_target("me@mini-1.example.lan").is_ok());
        assert!(check_target("mini-1").is_ok());
        for bad in ["", "-oProxyCommand=x", "a b", "me@x;y'", "$(x)", "a\nb"] {
            assert!(check_target(bad).is_err(), "{bad:?}");
        }
    }
}
