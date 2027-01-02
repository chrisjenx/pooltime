//! Read-only adapter over the local Claude Code CLI plus the actions the fleet can ask of it.
//!
//! `claude agents --json --all` is the documented source of truth. The per-job `state.json` is an
//! internal file that may change, so it only enriches rows and a missing or unreadable one sets
//! `degraded` instead of failing.

pub mod actions;
pub mod activity;
pub mod api_stall;
pub mod arrived;
pub mod at_prompt;
pub(crate) mod belongs;
pub mod board;
pub mod chain;
pub mod commands;
pub mod cron;
pub mod gh_rest;
pub mod jobfiles;
pub mod keep;
pub mod last;
pub mod list;
pub mod load;
pub mod lock;
mod lost;
pub mod model;
pub mod open_dialog;
pub mod peek;
pub mod pins;
pub mod pr_status;
pub mod prs;
pub mod pulls;
pub mod read_only;
pub mod refresh;
pub mod refs;
pub mod reply;
pub mod rewind;
pub mod say;
pub mod scan;
pub mod shell_call;
pub mod shown;
pub mod state;
pub mod transcript;
pub mod tune;
pub mod typed;
pub mod unwritten;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::process::Command;

pub use actions::Dispatched;
pub use load::{sample_load, LoadSampler};

pub(crate) const CLI_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug)]
pub struct ClaudeCli {
    /// Command to run, e.g. `["claude"]` or a wrapper script that sets `CLAUDE_CONFIG_DIR`.
    pub argv: Vec<String>,
    /// Explicit Claude Code config dir; wins over the environment.
    pub config_dir: Option<PathBuf>,
    /// Extra environment for every child process (also consulted for `CLAUDE_CONFIG_DIR`).
    pub env: HashMap<String, String>,
    /// Transcript scans, shared by every clone so each tick only reads what was appended.
    pub(crate) prs: Arc<prs::PrScanner>,
    /// The sessions' boards as last read, shared by every clone.
    pub(crate) boards: Arc<board::Boards>,
    /// The dialogs open in them as last read, shared by every clone.
    pub(crate) dialogs: Arc<open_dialog::OpenDialogs>,
    /// Those kept while they wait for an answer, shared by every clone.
    pub(crate) kept: Arc<keep::Kept>,
    /// Every session the last listing held, those tied to a terminal too, which
    /// [`ClaudeCli::list`] leaves out. Shared by every clone.
    pub(crate) everyone: Arc<std::sync::Mutex<Vec<list::Listed>>>,
    /// The background service's control socket, when not Claude Code's own. Test-only: it
    /// skips the check that the socket's folder is private to this user.
    #[cfg(test)]
    pub(crate) control_socket: Option<PathBuf>,
}

impl ClaudeCli {
    pub fn new(argv: Vec<String>) -> Self {
        ClaudeCli {
            argv,
            config_dir: None,
            env: HashMap::new(),
            prs: Arc::default(),
            boards: Arc::default(),
            dialogs: Arc::default(),
            kept: Arc::default(),
            everyone: Arc::default(),
            #[cfg(test)]
            control_socket: None,
        }
    }

    /// Talk to the background service on `sock` instead of Claude Code's own (tests).
    #[cfg(test)]
    pub(crate) fn set_control_socket(&mut self, sock: PathBuf) {
        self.control_socket = Some(sock);
    }

    /// Explicit override, else `CLAUDE_CONFIG_DIR` (from `env`, then the agent's own environment),
    /// else `~/.claude`.
    pub fn resolved_config_dir(&self) -> PathBuf {
        resolve_config_dir(self.config_dir.as_deref(), |k| {
            self.env.get(k).cloned().or_else(|| std::env::var(k).ok())
        })
    }

    /// Run the CLI with `args`; stdout on success.
    pub(crate) async fn run(&self, args: &[&str], cwd: Option<&Path>) -> Result<String> {
        self.run_for(args, cwd, CLI_TIMEOUT).await
    }

    /// [`Self::run`], killed after `timeout`.
    pub(crate) async fn run_for(
        &self,
        args: &[&str],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<String> {
        let out = self.run_capture(args, cwd, timeout).await?;
        if !out.status.success() {
            // Its complaint may be on stdout (`kept <id> — …`): the first line said, either way.
            let first = crate::fleet::agent::moves::said(&out.stderr, &out.stdout);
            bail!(
                "claude {} failed ({}): {first}",
                shown_args(args),
                out.status
            );
        }
        Ok(out.stdout)
    }

    /// Run the CLI with `args`, killed after `timeout` with all it started (the CLI may be a
    /// wrapper that doesn't `exec`); its exit status and output whatever the status (an error only
    /// when it could not run or took too long).
    pub(crate) async fn run_capture(
        &self,
        args: &[&str],
        cwd: Option<&Path>,
        timeout: Duration,
    ) -> Result<Ran> {
        let (program, base) = self
            .argv
            .split_first()
            .ok_or_else(|| anyhow!("empty claude command"))?;
        let mut cmd = Command::new(program);
        cmd.args(base)
            .args(args)
            .envs(&self.env)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        let output = async {
            // A program file just written (an update, a test's fake) can still be open for
            // writing in a child another thread is forking (`ETXTBSY`): try again shortly.
            let mut tries = 1u64;
            let child = loop {
                match cmd.spawn() {
                    Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 5 => {
                        tries += 1;
                        tokio::time::sleep(Duration::from_millis(20 * tries)).await;
                    }
                    r => break r?,
                }
            };
            let pid = child.id();
            let ends = child.wait_with_output();
            tokio::pin!(ends);
            // Declared last, so dropped first: the group is killed before its leader is reaped.
            let mut group = Group(pid);
            let out = (&mut ends).await;
            group.0 = None;
            out
        };
        let out = tokio::time::timeout(timeout, output)
            .await
            .map_err(|_| anyhow!("claude {} timed out", args.first().copied().unwrap_or("")))?
            .with_context(|| format!("running {program}"))?;
        Ok(Ran {
            status: out.status,
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// The process group of a run that has not ended: killed when dropped. What left it (a background
/// session's service has a session of its own) goes on.
pub(crate) struct Group(pub(crate) Option<u32>);

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Group {
    pub(crate) fn kill(&self) {
        let id = self.0.and_then(|p| libc::pid_t::try_from(p).ok());
        if let Some(id) = id.filter(|id| *id > 1) {
            // SAFETY: only sends a signal, to the group made for this run. Its number is not used
            // again while its leader is not reaped or anything of it still runs. (Nothing is left
            // of it only where the leader ended and what holds its output made a group of its own.)
            unsafe { libc::killpg(id, libc::SIGKILL) };
        }
    }
}

/// A finished run of the CLI ([`ClaudeCli::run_capture`]).
pub(crate) struct Ran {
    pub status: std::process::ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// `args` for an error message: what follows `--` (a session's prompt, the user's own text) is
/// left out, only its length said, and so is a `--name=` value (made from the prompt's first
/// words), so a failed start never echoes the prompt.
fn shown_args(args: &[&str]) -> String {
    let (opts, prompt) = match args.iter().position(|a| *a == "--") {
        Some(i) => (&args[..i], Some(&args[i + 1..])),
        None => (args, None),
    };
    let mut shown: Vec<String> = opts
        .iter()
        .map(|a| match a.strip_prefix("--name=") {
            Some(_) => "--name=<name>".to_owned(),
            None => (*a).to_owned(),
        })
        .collect();
    if let Some(p) = prompt {
        let chars: usize = p.iter().map(|a| a.chars().count()).sum();
        shown.push(format!("-- <prompt, {chars} chars>"));
    }
    shown.join(" ")
}

pub fn resolve_config_dir(
    explicit: Option<&Path>,
    get: impl Fn(&str) -> Option<String>,
) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Some(d) = get("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    PathBuf::from(
        get("HOME")
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| ".".into()),
    )
    .join(".claude")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_start_never_echoes_the_prompt() {
        let shown = shown_args(&[
            "--bg",
            "--name=fix-it",
            "--",
            "the secret plan for the login",
        ]);
        assert_eq!(shown, "--bg --name=<name> -- <prompt, 29 chars>");
        assert!(!shown.contains("fix-it"));
        assert_eq!(shown_args(&["agents", "--json"]), "agents --json");
    }

    #[test]
    fn config_dir_precedence() {
        let env = |k: &str| match k {
            "CLAUDE_CONFIG_DIR" => Some("/env/claude".to_string()),
            "HOME" => Some("/home/x".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_config_dir(Some(Path::new("/explicit")), env),
            PathBuf::from("/explicit")
        );
        assert_eq!(resolve_config_dir(None, env), PathBuf::from("/env/claude"));
        let home_only = |k: &str| (k == "HOME").then(|| "/home/x".to_string());
        assert_eq!(
            resolve_config_dir(None, home_only),
            PathBuf::from("/home/x/.claude")
        );
        let empty = |k: &str| (k == "CLAUDE_CONFIG_DIR").then(String::new);
        assert_eq!(resolve_config_dir(None, empty), PathBuf::from("./.claude"));
    }

    /// A wrapper that starts the CLI without `exec` takes it along.
    #[tokio::test]
    async fn a_run_that_times_out_leaves_no_child_behind() {
        let dir = tempfile::tempdir().unwrap();
        let (script, pid) = (dir.path().join("claude.sh"), dir.path().join("pid"));
        let body = format!(
            "sleep 300 &\necho $! > '{0}.part' && mv '{0}.part' '{0}'\nwait\n",
            pid.display()
        );
        std::fs::write(&script, body).unwrap();
        let cli = ClaudeCli::new(vec!["sh".into(), script.display().to_string()]);
        let run = cli.run_for(&["agents"], None, Duration::from_secs(5));
        let e = run.await.unwrap_err();
        assert_eq!(e.to_string(), "claude agents timed out");
        let child = std::fs::read_to_string(&pid).unwrap();
        let child: libc::pid_t = child.trim().parse().unwrap();
        for _ in 0..100 {
            // SAFETY: signal 0 only asks whether the process is there.
            if unsafe { libc::kill(child, 0) } != 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the wrapper's child still runs");
    }

    #[tokio::test]
    async fn a_failure_says_the_first_line_of_stderr_else_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("claude.sh");
        std::fs::write(
            &script,
            "case \"$1\" in\n  rm) echo \"kept $2 - its worktree has changes\"; exit 1 ;;\n  \
             *) echo; echo 'Error: no such job' >&2; exit 2 ;;\nesac\n",
        )
        .unwrap();
        let cli = ClaudeCli::new(vec!["sh".into(), script.display().to_string()]);
        let e = cli.run(&["rm", "abcd1234"], None).await.unwrap_err();
        assert!(
            e.to_string()
                .ends_with(": kept abcd1234 - its worktree has changes"),
            "{e}"
        );
        let e = cli.run(&["stop", "abcd1234"], None).await.unwrap_err();
        assert!(e.to_string().ends_with(": Error: no such job"), "{e}");
    }

    #[test]
    fn cli_env_wins_over_process_env() {
        let mut cli = ClaudeCli::new(vec!["claude".into()]);
        cli.env
            .insert("CLAUDE_CONFIG_DIR".into(), "/wrapped".into());
        assert_eq!(cli.resolved_config_dir(), PathBuf::from("/wrapped"));
        cli.config_dir = Some("/explicit".into());
        assert_eq!(cli.resolved_config_dir(), PathBuf::from("/explicit"));
    }
}
