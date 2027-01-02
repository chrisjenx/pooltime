//! Clone a GitHub project a new session asks for and this machine has no copy of
//! ([`crate::fleet::proto::Command::Dispatch`]'s `clone`).
//!
//! Into `<root>/<name>`, by way of a hidden folder renamed when the clone is whole, so a half
//! clone is never listed as a repo. Over SSH first (the machine's GitHub key), then HTTPS (a
//! public repo, or a credential helper); never a prompt.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context};
use tokio::io::AsyncReadExt;

use crate::fleet::claude::Group;
use crate::fleet::proto::valid_github_project;

/// How long a clone for a new session may take in all: waiting for another clone, then every URL.
/// Well under the server's [`crate::fleet::server::routes::CLONE_WAIT`], so that it hears of a
/// clone that takes too long in time to start the session on a machine with a copy.
pub const START_BUDGET: Duration = Duration::from_secs(200);
/// Likewise for a moved session, which nobody waits for at a prompt.
pub const MOVE_BUDGET: Duration = Duration::from_secs(480);

/// One clone at a time: two sessions asking for the same repo get one clone.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Clone `project` (`owner/repo`) from GitHub into `root` within `budget`; its folder. A folder already there
/// that is a clone of it is used as is.
pub async fn clone(root: &Path, project: &str, budget: Duration) -> anyhow::Result<PathBuf> {
    if !valid_github_project(project) {
        bail!("{project:?} is not a GitHub project (owner/repo)");
    }
    let urls = [
        format!("git@github.com:{project}.git"),
        format!("https://github.com/{project}.git"),
    ];
    clone_from(&["git"], root, project, &urls, budget).await
}

/// [`clone`] from the first of `urls` that works, with `git` as the command.
async fn clone_from(
    git: &[&str],
    root: &Path,
    project: &str,
    urls: &[String],
    budget: Duration,
) -> anyhow::Result<PathBuf> {
    let deadline = tokio::time::Instant::now() + budget;
    let _one = tokio::time::timeout_at(deadline, LOCK.lock())
        .await
        .map_err(|_| {
            anyhow::anyhow!(
                "could not clone {project}: another clone was still running after {}s",
                budget.as_secs()
            )
        })?;
    clone_in_turn(git, root, project, urls, (budget, deadline)).await
}

/// [`clone_from`], once no other clone runs. `deadline`: when its `budget` is over.
async fn clone_in_turn(
    git: &[&str],
    root: &Path,
    project: &str,
    urls: &[String],
    (budget, deadline): (Duration, tokio::time::Instant),
) -> anyhow::Result<PathBuf> {
    let name = project.rsplit('/').next().unwrap_or(project);
    let dest = root.join(name);
    if dest.exists() {
        if origin_is(&dest, project).await {
            return Ok(dest);
        }
        bail!(
            "{} is there but is not a clone of {project}: move it, or start in it by name",
            dest.display()
        );
    }
    std::fs::create_dir_all(root).with_context(|| format!("make {}", root.display()))?;
    sweep_left(root, name);
    let tmp = root.join(format!(".{name}.cloning-{}", std::process::id()));
    let mut errors = Vec::new();
    for url in urls {
        let _ = std::fs::remove_dir_all(&tmp);
        let cloned = git_clone(git, url, &tmp, deadline).await;
        match cloned.and_then(|in_time| {
            in_time.with_context(|| format!("took over {}s in all", budget.as_secs()))
        }) {
            Ok(()) => {
                std::fs::rename(&tmp, &dest)
                    .with_context(|| format!("move the clone to {}", dest.display()))?;
                tracing::info!(%project, dest = %dest.display(), "cloned for a new session");
                return Ok(dest);
            }
            Err(e) => errors.push(format!("{url}: {e:#}")),
        }
    }
    let _ = std::fs::remove_dir_all(&tmp);
    bail!("could not clone {project}: {}", errors.join("; "))
}

/// Remove what agents that ended in the middle of a clone of `name` left in `root`.
fn sweep_left(root: &Path, name: &str) {
    let prefix = format!(".{name}.cloning-");
    for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let file = e.file_name();
        let pid = file.to_str().and_then(|f| f.strip_prefix(&prefix));
        let pid = pid.and_then(|p| p.parse::<u32>().ok());
        if pid.is_some_and(|p| !crate::fleet::peers::entry::pid_alive(p)) {
            if let Err(e) = std::fs::remove_dir_all(e.path()) {
                tracing::warn!("removing what was left of a clone of {name}: {e}");
            }
        }
    }
}

/// How long a fetch may take.
const FETCH_FOR: Duration = Duration::from_secs(240);

/// `git fetch` the remote `origin` of the repo at `dir` (a moved session's commits may be on it
/// already), non-interactively, as a clone is.
pub async fn fetch(dir: &Path) -> anyhow::Result<()> {
    fetch_remote(dir, "origin").await
}

/// [`fetch`] from the remote named `remote` of the repo at `dir` (a name from its config, never
/// a URL or an option).
pub async fn fetch_remote(dir: &Path, remote: &str) -> anyhow::Result<()> {
    if !crate::fleet::agent::moves::gitssh::remote_name_ok(remote) {
        bail!("not a remote's name");
    }
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["fetch", "--quiet", "--no-tags", "--", remote])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(FETCH_FOR, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("took over {}s", FETCH_FOR.as_secs()))?
        .context("run git")?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    bail!("git fetch failed ({}): {}", out.status, last.trim())
}

/// The record of the repos this agent cloned for sessions (absolute paths), in its state dir.
fn record_file(state_dir: &Path) -> PathBuf {
    state_dir.join("cloned-repos.json")
}

fn recorded(state_dir: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read(record_file(state_dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Remember that the agent cloned `dir` for a session ([`is_ours`]).
pub fn remember(state_dir: &Path, dir: &Path) -> anyhow::Result<()> {
    let mut all = recorded(state_dir);
    if all.insert(dir.to_string_lossy().into_owned()) {
        crate::fsutil::create_private_dir(state_dir)?;
        crate::fsutil::atomic_write(&record_file(state_dir), &serde_json::to_vec(&all)?, 0o600)?;
    }
    Ok(())
}

/// The agent cloned `dir` because a session was asked for in it (and it is still there).
pub fn is_ours(state_dir: &Path, dir: &Path) -> bool {
    dir.is_dir() && recorded(state_dir).contains(dir.to_string_lossy().as_ref())
}

/// How long a clone that was stopped may take to be gone. It is killed, so only a disk that hangs
/// takes longer, or something it left running on its own that still holds its error output.
const GONE: Duration = Duration::from_secs(20);
/// How long before it is killed again.
const AGAIN: Duration = Duration::from_millis(50);

/// `git clone`; `None` when it took until `deadline`. Then it is stopped with all it started (what
/// fetches and unpacks runs beside it), and waited for ([`GONE`]): what still ran would write to `into`.
async fn git_clone(
    git: &[&str],
    url: &str,
    into: &Path,
    deadline: tokio::time::Instant,
) -> anyhow::Result<Option<()>> {
    if tokio::time::Instant::now() >= deadline {
        return Ok(None);
    }
    let mut cmd = tokio::process::Command::new(git[0]);
    cmd.args(&git[1..])
        .args(["clone", "--quiet", "--", url])
        .arg(into)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = cmd.spawn().context("run git")?;
    let mut says = child.stderr.take().context("run git")?;
    // Declared after it, so dropped first: the group is killed before its leader is reaped.
    let mut group = Group(child.id());
    let mut err = Vec::new();
    let ends = async {
        // It ends once none of them holds it any more.
        says.read_to_end(&mut err).await?;
        child.wait().await
    };
    let Ok(status) = tokio::time::timeout_at(deadline, ends).await else {
        // Again and again: one that is being started right then can miss it (seen on macOS). The
        // leader isn't reaped yet, so the group's number is still its own.
        let killed = async {
            loop {
                group.kill();
                let rest = says.read_to_end(&mut err);
                if tokio::time::timeout(AGAIN, rest).await.is_ok() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout(GONE, killed).await;
        return Ok(None);
    };
    let status = status.context("run git")?;
    group.0 = None;
    if status.success() {
        return Ok(Some(()));
    }
    let err = String::from_utf8_lossy(&err);
    let last = err
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    bail!("git clone failed ({}): {}", status, last.trim())
}

/// `dir`'s `origin` is `project` on GitHub (SSH or HTTPS, with or without `.git`).
async fn origin_is(dir: &Path, project: &str) -> bool {
    let Ok(out) = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .stdin(Stdio::null())
        .output()
        .await
    else {
        return false;
    };
    let url = String::from_utf8_lossy(&out.stdout);
    let url = url.trim().trim_end_matches('/').trim_end_matches(".git");
    out.status.success()
        && [
            "git@github.com:",
            "https://github.com/",
            "ssh://git@github.com/",
        ]
        .iter()
        .any(|p| {
            url.strip_prefix(p)
                .is_some_and(|r| r.eq_ignore_ascii_case(project))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// A local repo with one commit, as a clone source.
    fn source(dir: &Path) -> String {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("README"), "hi").unwrap();
        git(dir, &["add", "."]);
        git(
            dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-qm",
                "one",
            ],
        );
        dir.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_clone_out_of_time_fails_and_leaves_nothing() {
        assert!(START_BUDGET + Duration::from_secs(60) < crate::fleet::server::routes::CLONE_WAIT);
        let d = tempfile::tempdir().unwrap();
        let urls = [source(&d.path().join("src"))];
        let root = d.path().join("git");
        let e = clone_from(&["git"], &root, "acme/app", &urls, Duration::ZERO)
            .await
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("could not clone acme/app"),
            "{e:#}"
        );
        let left = std::fs::read_dir(&root).map_or(0, |r| r.count());
        assert_eq!(left, 0);
    }

    /// `git clone` starts others that write into the folder, and those end with it.
    #[tokio::test]
    async fn nothing_of_a_clone_out_of_time_goes_on_writing() {
        // As `git clone --quiet -- <url> <into>`: one that it started writes there, for longer than
        // is waited for it.
        const GIT: &str = r#"(for i in $(seq 1500); do mkdir -p "$5/$i"; sleep 0.02; done) & wait"#;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("git");
        let git = ["sh", "-c", GIT, "git"];
        let urls = ["one".to_owned(), "two".to_owned()];
        let limit = Duration::from_millis(300);
        // Not in turn with the other tests' clones, whose time would count.
        let until = (limit, tokio::time::Instant::now() + limit);
        let e = clone_in_turn(&git, &root, "acme/app", &urls, until)
            .await
            .unwrap_err();
        assert!(format!("{e:#}").contains("in all"), "{e:#}");
        for _ in 0..10 {
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn the_first_url_that_works_is_cloned_into_the_root() {
        let t = tempfile::tempdir().unwrap();
        let src = source(&t.path().join("src"));
        let root = t.path().join("git");
        let urls = [t.path().join("missing").to_string_lossy().into_owned(), src];
        let dest = clone_from(&["git"], &root, "acme/app", &urls, MOVE_BUDGET)
            .await
            .unwrap();
        assert_eq!(dest, root.join("app"));
        assert!(dest.join("README").is_file());
        // No half clone left beside it.
        let names: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("app")]);
    }

    #[tokio::test]
    async fn a_failed_clone_says_why_and_leaves_nothing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("git");
        let urls = [t.path().join("missing").to_string_lossy().into_owned()];
        let e = clone_from(&["git"], &root, "acme/app", &urls, MOVE_BUDGET)
            .await
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("could not clone acme/app"),
            "{e:#}"
        );
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_folder_of_that_name_is_used_only_when_it_is_that_project() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("git");
        let app = root.join("app");
        source(&app);
        let urls: [String; 0] = [];
        let e = clone_from(&["git"], &root, "acme/app", &urls, MOVE_BUDGET)
            .await
            .unwrap_err();
        assert!(
            format!("{e:#}").contains("is not a clone of acme/app"),
            "{e:#}"
        );
        git(
            &app,
            &["remote", "add", "origin", "git@github.com:acme/app.git"],
        );
        assert_eq!(
            clone_from(&["git"], &root, "acme/app", &urls, MOVE_BUDGET)
                .await
                .unwrap(),
            app
        );
    }

    #[tokio::test]
    async fn what_an_agent_that_died_left_of_its_clone_goes_with_the_next_one() {
        let t = tempfile::tempdir().unwrap();
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        // SAFETY: getppid has no preconditions.
        let lives = unsafe { libc::getppid() };
        let left = |name: &str, pid: &str| {
            let dir = t.path().join(format!(".{name}.cloning-{pid}"));
            std::fs::create_dir_all(dir.join(".git")).unwrap();
            dir
        };
        let dead = left("app", &ended.id().to_string());
        let stay = [
            left("app", &lives.to_string()),
            left("app", "notes"),
            left("other", &ended.id().to_string()),
        ];
        let urls = ["/nonexistent/app".to_owned()];
        let r = clone_from(&["git"], t.path(), "acme/app", &urls, MOVE_BUDGET).await;
        assert!(r.is_err());
        assert!(!dead.exists());
        assert!(stay.iter().all(|d| d.exists()));
    }

    #[test]
    fn a_clone_is_remembered_as_the_agents_own() {
        let t = tempfile::tempdir().unwrap();
        let state = t.path().join("fleet");
        let (dir, other) = (t.path().join("app"), t.path().join("other"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert!(!is_ours(&state, &dir));
        remember(&state, &dir).unwrap();
        remember(&state, &dir).unwrap();
        assert!(is_ours(&state, &dir));
        assert!(!is_ours(&state, &other));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!is_ours(&state, &dir), "gone: nothing to trust");
    }

    #[tokio::test]
    async fn only_a_github_project_is_cloned() {
        let t = tempfile::tempdir().unwrap();
        for bad in ["app", "../x", "-o/x", "a/b/c", "a/.."] {
            assert!(clone(t.path(), bad, START_BUDGET).await.is_err(), "{bad}");
        }
    }
}
