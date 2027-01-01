//! Runs a script that the owner approved for a check of an assistant's list
//! ([`Command::RunCheck`], [`crate::fleet::list::checks`]).
//!
//! Only the very text whose digest came with it runs: it goes to its interpreter as an argument, so there
//! is no file that could be changed on the way. What the request links is handed over beside it, as
//! arguments and as JSON on standard input, and is never a part of the script. It runs in the project's
//! checkout with little of this agent's environment, for [`LIMIT`] at most, and all that it started ends
//! with it. No error or log line repeats what it said.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::config::{expand_home, AgentConfig};
use super::profiles::ProfileSet;
use crate::fleet::claude::Group;
use crate::fleet::list::checks::{reads_with, says};
use crate::fleet::proto::{CheckSaid, Command};
use crate::release::sha256_hex;
use crate::secrets::Secret;

/// How long a script may take.
pub const LIMIT: Duration = Duration::from_secs(60);
/// The most it may print, in bytes: its answer is one line.
const MAX_OUT: u64 = 4096;
/// How long its output is waited for once it was ended: something it left running on its own may hold it.
const GONE: Duration = Duration::from_secs(5);
/// How long before what is left of it is killed again.
const AGAIN: Duration = Duration::from_millis(50);
/// What it gets of this agent's environment, besides `PATH`.
const KEPT: [&str; 7] = [
    "HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TMPDIR", "SHELL",
];

const PASSED: &str = "passed";
const NOT_YET: &str = "not yet";
const UNKNOWN: &str = "unknown";

pub async fn run(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    command: &Command,
) -> anyhow::Result<CheckSaid> {
    let Command::RunCheck {
        run,
        project,
        profile,
        script,
        digest,
        request,
        links,
    } = command
    else {
        bail!("not a check");
    };
    if sha256_hex(script.as_bytes()) != *digest {
        bail!("the script is not the one that was approved: it was not run");
    }
    let repos: Vec<PathBuf> = cfg.all_repos().values().map(|p| expand_home(p)).collect();
    let (wanted, machine) = (project.clone(), cfg.machine.clone());
    let dir = profiles.get(profile).map(|p| p.dir.clone());
    let look = move || {
        let signin = dir.and_then(|d| crate::fleet::claude::pr_status::profile_signin(&d));
        let at = checkout(&repos, &wanted);
        (
            at.with_context(|| format!("{wanted} is not on {machine}")),
            signin,
        )
    };
    let (at, signin) = tokio::task::spawn_blocking(look).await?;
    let job = Job {
        script,
        request,
        links,
        at: &at?,
        signin,
    };
    let (said, why) = job.answer(LIMIT).await?;
    Ok(CheckSaid {
        run: run.clone(),
        digest: digest.clone(),
        said: said.into(),
        why,
    })
}

/// The folder of `project` (`owner/repo`, or a folder in it) among `repos`.
fn checkout(repos: &[PathBuf], project: &str) -> Option<PathBuf> {
    let mut parts = project.splitn(3, '/');
    let repo = format!("{}/{}", parts.next()?, parts.next()?);
    let is = |p: &&PathBuf| {
        let origin = crate::fleet::claude::prs::origin_cached(&p.to_string_lossy());
        origin.is_some_and(|o| o.eq_ignore_ascii_case(&repo))
    };
    let root = repos.iter().find(is)?.canonicalize().ok()?;
    let at = match parts.next() {
        Some(folder) => root.join(folder).canonicalize().ok()?,
        None => root.clone(),
    };
    (at.starts_with(&root) && at.is_dir()).then_some(at)
}

struct Job<'a> {
    script: &'a str,
    request: &'a str,
    links: &'a [String],
    at: &'a Path,
    signin: Option<Secret>,
}

impl Job<'_> {
    fn command(&self) -> anyhow::Result<tokio::process::Command> {
        let reader = reads_with(self.script).context("nothing here reads that script")?;
        let mut cmd = tokio::process::Command::new(reader[0]);
        cmd.args(&reader[1..]).arg(self.script);
        // What a shell calls `$0`; Python has that already.
        if !reader[0].starts_with("python") {
            cmd.arg("check");
        }
        cmd.args(self.links).current_dir(self.at).env_clear();
        for key in KEPT {
            if let Some(v) = std::env::var_os(key) {
                cmd.env(key, v);
            }
        }
        // Never a folder that is meant from where it runs.
        let path = std::env::var_os("PATH").unwrap_or_default();
        cmd.env("PATH", absolute(&path)?);
        cmd.env("GH_PROMPT_DISABLED", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        if let Some(s) = &self.signin {
            cmd.env("GH_TOKEN", s.expose());
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        Ok(cmd)
    }

    /// Run it: its answer, and why.
    async fn answer(&self, limit: Duration) -> anyhow::Result<(&'static str, String)> {
        let mut child = self.command()?.spawn().context("it did not start")?;
        let pid = child.id().context("it did not start")?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        // Declared after it, so dropped first: the group is killed before its leader is reaped.
        let mut group = Group(Some(pid));
        let input = json!({ "request": self.request, "links": self.links }).to_string();
        // One that doesn't read it is fine.
        let give = async {
            if let Some(mut i) = stdin {
                let _ = i.write_all(input.as_bytes()).await;
            }
        };
        let read = tokio::spawn(async move {
            let mut out = Vec::new();
            if let Some(o) = stdout {
                let _ = o.take(MAX_OUT + 1).read_to_end(&mut out).await;
            }
            out
        });
        let ends = async { tokio::join!(give, ended(pid)).1 };
        let in_time = tokio::time::timeout(limit, ends).await.is_ok();
        // Also what it left running. Its leader isn't reaped yet, so the group's number is its own.
        // Twice: one that is being started right then can miss the first (seen on macOS).
        group.kill();
        tokio::time::sleep(AGAIN).await;
        group.kill();
        let status = child.wait().await.context("it could not be waited for")?;
        group.0 = None;
        if !in_time {
            read.abort();
            let why = format!("took over {} seconds", limit.as_secs());
            return Ok((UNKNOWN, why));
        }
        let out = tokio::time::timeout(GONE, read).await;
        let out = out.ok().and_then(Result::ok).unwrap_or_default();
        Ok(match status.success() {
            true => answer(&out),
            false => (UNKNOWN, "failed".into()),
        })
    }
}

/// The folders of `path` that are the same from wherever it is used.
fn absolute(path: &OsStr) -> anyhow::Result<OsString> {
    let dirs = std::env::split_paths(path).filter(|p| p.is_absolute());
    Ok(std::env::join_paths(dirs)?)
}

/// Wait until process `pid`, a child of this one, has ended, and leave it to be reaped.
async fn ended(pid: u32) {
    let wait = move || loop {
        // SAFETY: `info` is only written to. The child is ours and not reaped before this returns.
        let done = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let flags = libc::WEXITED | libc::WNOWAIT;
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags)
        };
        let again = std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
        if done == 0 || !again {
            return;
        }
    };
    let _ = tokio::task::spawn_blocking(wait).await;
}

/// What a script printed: `passed`, `not yet` or `unknown`, and after a tab or a colon why, on one line.
/// Anything else is no answer.
fn answer(out: &[u8]) -> (&'static str, String) {
    let none = (UNKNOWN, "gave no answer".to_owned());
    let Ok(text) = std::str::from_utf8(out) else {
        return none;
    };
    let text = text.trim();
    if out.len() as u64 > MAX_OUT || text.contains('\n') {
        return none;
    }
    let (said, why) = text.split_once(['\t', ':']).unwrap_or((text, ""));
    let all = [PASSED, NOT_YET, UNKNOWN];
    match all.into_iter().find(|a| *a == said.trim_end()) {
        Some(said) => (said, says(why)),
        None => none,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run_in(dir: &Path, script: &str, links: &[&str], limit: u64) -> (String, String) {
        let links: Vec<String> = links.iter().map(|l| l.to_string()).collect();
        let job = Job {
            script,
            request: "R3",
            links: &links,
            at: dir,
            signin: Some(Secret::new("made-up")),
        };
        let (said, why) = job.answer(Duration::from_secs(limit)).await.unwrap();
        (said.into(), why)
    }

    #[tokio::test]
    async fn a_script_answers_with_what_it_prints() {
        let d = tempfile::tempdir().unwrap();
        let sh = |s: &str| format!("#!/bin/sh\n{s}");
        for (script, said, why) in [
            (
                sh("printf 'passed\\tv1.2 is out\\n'"),
                PASSED,
                "v1.2 is out",
            ),
            (sh("echo 'not yet: v1.1 is out'"), NOT_YET, "v1.1 is out"),
            (sh("echo passed"), PASSED, ""),
            (sh("echo passed; exit 1"), UNKNOWN, "failed"),
            (sh("exit 0"), UNKNOWN, "gave no answer"),
            (sh("echo passed; echo more"), UNKNOWN, "gave no answer"),
            (sh("echo passed by a hair"), UNKNOWN, "gave no answer"),
            // Its end says nothing: `tr` may find its reader gone once that has read enough.
            (
                sh("head -c 9000 /dev/zero | tr '\\0' x; exit 0"),
                UNKNOWN,
                "gave no answer",
            ),
            (sh("kill -9 $$"), UNKNOWN, "failed"),
        ] {
            let got = run_in(d.path(), &script, &[], 50).await;
            assert_eq!(got, (said.to_owned(), why.to_owned()), "{script}");
        }
    }

    /// What a request links is data: nothing in it is run, and nothing of the folder it runs in is loaded.
    #[tokio::test]
    async fn arguments_are_data() {
        let d = tempfile::tempdir().unwrap();
        let evil = "https://x.example/$(touch${IFS}made);`touch${IFS}made`'\"";
        let bash = "#!/usr/bin/env bash\nread -r all\n[ \"$1\" = \"$(printf %s \"$1\")\" ] && echo \"passed: $# $1 $all\"";
        let (said, why) = run_in(d.path(), bash, &[evil, "https://x.example/2"], 50).await;
        assert_eq!(said, PASSED);
        assert!(why.starts_with(&format!("2 {evil} {{")), "{why}");
        assert!(why.contains(r#""request":"R3""#), "{why}");
        std::fs::write(d.path().join("json.py"), "raise SystemExit(3)").unwrap();
        let python = "#!/usr/bin/env python3\nimport json, sys\nr = json.load(sys.stdin)\nassert sys.argv[1:] == r['links']\nprint('passed: ' + r['request'])";
        let got = run_in(d.path(), python, &[evil], 50).await;
        assert_eq!(got, (PASSED.into(), "R3".into()));
        assert!(!d.path().join("made").exists());
    }

    #[tokio::test]
    async fn it_gets_little_of_the_agents_environment() {
        let d = tempfile::tempdir().unwrap();
        let path = absolute(OsStr::new("/bin:.::bin:/usr/bin")).unwrap();
        assert_eq!(path, "/bin:/usr/bin");
        // Cargo sets this one for each test.
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let script =
            "#!/bin/sh\necho \"passed: ${CARGO_MANIFEST_DIR-none} ${GH_TOKEN-none} $(pwd -P)\"";
        let (_, why) = run_in(d.path(), script, &[], 50).await;
        let at = d.path().canonicalize().unwrap();
        assert!(why.starts_with("none made-up "), "{why}");
        assert!(at
            .to_string_lossy()
            .starts_with(why.split(' ').nth(2).unwrap()));
    }

    /// It is ended with all that it started, and so is what it leaves behind when it ends in time.
    #[tokio::test]
    async fn nothing_of_it_outlives_its_time() {
        for (last, limit, said) in [("wait", 1, UNKNOWN), ("echo passed", 50, PASSED)] {
            let d = tempfile::tempdir().unwrap();
            let script = format!("#!/bin/sh\nsleep 600 &\necho $! > pid\n{last}");
            let (got, why) = run_in(d.path(), &script, &[], limit).await;
            assert_eq!(got, said, "{why}");
            let pid = std::fs::read_to_string(d.path().join("pid")).unwrap();
            let pid: libc::pid_t = pid.trim().parse().unwrap();
            // SAFETY: signal 0 sends nothing.
            let there = || unsafe { libc::kill(pid, 0) } == 0;
            let until = std::time::Instant::now() + Duration::from_secs(30);
            while there() && std::time::Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!there(), "{last}");
        }
    }

    fn repo(dir: &Path, origin: &str) {
        std::fs::create_dir_all(dir.join("app")).unwrap();
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", origin][..],
        ] {
            let mut git = std::process::Command::new("git");
            let done = git.arg("-C").arg(dir).args(args).status().unwrap();
            assert!(done.success());
        }
    }

    /// "Done when" of part 5, on the machine: the approved script runs, and no other.
    #[tokio::test]
    async fn only_the_script_that_was_approved_runs_and_only_where_the_project_is() {
        let d = tempfile::tempdir().unwrap();
        let shop = d.path().join("shop");
        repo(&shop, "https://github.com/acme/shop.git");
        std::os::unix::fs::symlink(d.path(), shop.join("out")).unwrap();
        let mut cfg = AgentConfig::new("x".into(), "x".into(), "m1".into(), PathBuf::new());
        cfg.repos = [("shop".to_owned(), shop.to_string_lossy().into_owned())].into();
        let cli = crate::fleet::claude::ClaudeCli::new(vec!["/nonexistent/claude".into()]);
        let profiles = ProfileSet::new(&cfg, &cli, d.path()).unwrap();
        let script = "#!/bin/sh\ntouch ran\necho \"passed: $1\"";
        let ask = |project: &str, script: &str, digest: &str| Command::RunCheck {
            run: "n1".into(),
            project: project.into(),
            profile: "claude".into(),
            script: script.into(),
            digest: digest.into(),
            request: "R3".into(),
            links: vec!["https://github.com/acme/shop/pull/7".into()],
        };
        let digest = sha256_hex(script.as_bytes());
        let not = |r: anyhow::Result<CheckSaid>| format!("{:#}", r.unwrap_err());
        for (project, text, why) in [
            (
                "acme/shop",
                "#!/bin/sh\ntouch ran",
                "not the one that was approved",
            ),
            ("acme/other", script, "acme/other is not on m1"),
            ("acme/shop/none", script, "is not on m1"),
            ("acme/shop/out", script, "is not on m1"),
            ("acme/shop/../..", script, "is not on m1"),
        ] {
            let got = not(run(&cfg, &profiles, &ask(project, text, &digest)).await);
            assert!(got.contains(why), "{got}");
        }
        assert!(!shop.join("ran").exists() && !d.path().join("ran").exists());
        let said = run(&cfg, &profiles, &ask("acme/shop/app", script, &digest)).await;
        let want = CheckSaid {
            run: "n1".into(),
            digest,
            said: PASSED.into(),
            why: "https://github.com/acme/shop/pull/7".into(),
        };
        assert_eq!(said.unwrap(), want);
        assert!(shop.join("app/ran").exists());
    }
}
