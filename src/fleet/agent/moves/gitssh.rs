//! A moved session's commits with git ([`crate::fleet::proto::capability::MOVE_GIT_SSH`]),
//! with a `git bundle` in the pack as the safety net:
//!
//! - The source pins the session's commit (its work-in-progress commit, else HEAD) in
//!   `refs/pooltime/moving/<session>/<move>` ([`super::git::pin`]). The pack carries the
//!   work-in-progress commit ([`super::git::bundle_wip`]), never through a shared remote, and
//!   also the commits' bundle ([`super::git::bundle`]), a safety net, unless `git ls-remote` shows
//!   the session's commit on the git remote ([`on_remote`]).
//! - First ([`GitWay::Fetch`]): the target fetches that ref and the session's branch, and only
//!   those, from the source's repo over fleet SSH ([`fetch_from_source`]), the way rsync reaches
//!   the other agent ([`super::ship`]): the move's own SSH config, through the fleet server. On
//!   the source, `pooltime agent move-git upload-pack <move>` serves only those two refs of a
//!   move it is the source of, while the move waits for the target ([`upload_pack`]).
//! - Or ([`GitWay::Push`]): the source pushes the pinned ref into the target's repo as
//!   `refs/pooltime/incoming/<move>/head` ([`push_to_target`]); the target's
//!   `pooltime agent move-git receive-pack` takes only refs under that prefix, into a repo it
//!   has by name, for a move it has not heard of yet ([`receive_pack`]).
//! - Then the pack's bundle, when it applies ([`GitWay::Pack`] when the check found no other
//!   way): the fleet carries the commits, so nothing is published.
//! - Last, the git remote, only when the fleet can't carry them (no bundle, it doesn't apply,
//!   or it did not fit the pack): no push when the session's commit is there already; else the
//!   source pushes the commits (never the work in progress) to a temporary branch
//!   `pooltime/move/<move id>` with `--no-verify` ([`push_temp`]), when the target asks
//!   ([`crate::fleet::proto::Command::MoveGitPush`], [`remote_push`]), or at once when the pack
//!   could not carry them and ssh is no way. It is noted in a ledger so it is swept once the
//!   move is over ([`sweep`]); the target deletes it once it has fetched and checked the
//!   commits ([`bring`]). The target fetches only through its own remote that is the same repo
//!   as the source's ([`matching_remote`]), never a URL it is sent.
//!
//! Move ids, ref names and repo names are checked on both ends. What the owner sees of a
//! failure names no path ([`super::server_note`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::git::CodeState;
use super::ship::{GitSsh, Ship};
use super::{record, DIR};
use crate::fleet::proto::{
    CheckFinding, CheckKind, GitPushed, GitRemote, GitRoutes, GitSurvey, GitWay,
};
use crate::fleet::proto::{MoveSide, MoveStep};

/// `pooltime agent move-git <action>`: serve a fetch of a move's commits (the source).
pub const UPLOAD_PACK: &str = "upload-pack";
/// `pooltime agent move-git <action>`: take a push of a move's commits (the target).
pub const RECEIVE_PACK: &str = "receive-pack";
/// `pooltime agent move-git <action>`: say this machine can serve git for a move.
pub const PROBE: &str = "probe";
/// What [`PROBE`] prints first.
pub const PROBE_OK: &str = "pooltime move-git: ok";
/// The source's list of the temporary branches it pushed to a git remote ([`Pushed`]).
const LEDGER: &str = "temp-branches.ledger";
/// The target's note of the repo a source pushed into, beside the move's record
/// (`<id>.gitin`): the refs go if the move never comes.
pub const MARK: &str = "gitin";
/// The target's hooks for a push (`<id>.githooks/`).
const HOOKS: &str = "githooks";
/// The longest a fetch or push over fleet SSH may take.
const SSH_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The longest a probe of a machine over fleet SSH may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// The temporary branch a move's commits go to on the git remote: named after the move, never
/// the session (the repo may be public).
pub fn temp_branch(move_id: &str) -> String {
    format!("pooltime/move/{move_id}")
}

/// Where the target keeps what came for move `move_id`.
pub fn incoming_prefix(move_id: &str) -> String {
    format!("refs/pooltime/incoming/{move_id}/")
}

/// The target's ref for the source's pinned commit.
pub fn incoming_head(move_id: &str) -> String {
    format!("{}head", incoming_prefix(move_id))
}

/// The remote command for `action` (git appends the move id as its "path").
fn served(action: &str) -> String {
    format!("\"$POOLTIME_BIN\" agent move-git {action}")
}

/// A repo name the target's config has and a shell passes as it is.
pub fn plain_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Whether `r` is a ref name git takes (`git check-ref-format`).
fn ref_ok(r: &str) -> bool {
    !r.starts_with('-')
        && crate::fleet::git::command()
            .args(["check-ref-format", r])
            .output()
            .is_ok_and(|o| o.status.success())
}

/// The git dir holding a checkout's refs and objects (its common dir), absolute.
fn common_dir(dir: &Path) -> Result<PathBuf> {
    let d = super::git_out(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    Ok(PathBuf::from(d))
}

/// `git upload-pack` for `pooltime agent move-git upload-pack <move>` on the source: only for a
/// move this agent is the source of whose pack is made (its commits pinned) and not yet ended,
/// serving only the move's pinned ref and the session's branch (every other ref hidden, and no
/// object asked for by id), from the repo the record names. Protocol v0, whatever the client
/// asks, so the hidden refs can't be fetched by id.
pub fn upload_pack(state_dir: &Path, move_id: &str) -> Result<std::process::Command> {
    if !record::valid_id(move_id) {
        bail!("not a move id");
    }
    let rec = record::load(&state_dir.join(DIR), move_id)
        .with_context(|| format!("this machine has no record of move {move_id}"))?;
    if rec.side != MoveSide::Source
        || rec.finished()
        || rec.git.is_none()
        || !matches!(rec.step, MoveStep::Uploading | MoveStep::Uploaded)
    {
        bail!("move {move_id} is not waiting here for its commits to be fetched");
    }
    let code = rec
        .code
        .as_ref()
        .context("the move's commits are not pinned")?;
    let pinned = super::git::moving_ref(&rec.session_id, &rec.id);
    if code.wip_ref.as_deref() != Some(pinned.as_str()) {
        bail!("the move's commits are not pinned");
    }
    let cwd = rec
        .workdir
        .as_deref()
        .context("the session's folder is not known")?;
    let git_dir = common_dir(cwd)?;
    let at = code.wip.as_deref().unwrap_or(&code.head);
    if super::git_out(&git_dir, &["rev-parse", "--verify", "--quiet", &pinned]).ok()
        != Some(at.to_owned())
    {
        bail!("the move's pinned commit is gone");
    }
    let mut cmd = crate::fleet::git::command();
    cmd.stdin(Stdio::inherit()).env_remove("GIT_PROTOCOL");
    for hide in ["refs/", "HEAD"] {
        cmd.arg("-c").arg(format!("uploadpack.hideRefs={hide}"));
    }
    cmd.arg("-c").arg(format!("uploadpack.hideRefs=!{pinned}"));
    if let Some(b) = code
        .branch
        .as_deref()
        .filter(|b| ref_ok(&format!("refs/heads/{b}")))
    {
        cmd.arg("-c")
            .arg(format!("uploadpack.hideRefs=!refs/heads/{b}"));
    }
    for allow in [
        "allowAnySHA1InWant",
        "allowTipSHA1InWant",
        "allowReachableSHA1InWant",
    ] {
        cmd.arg("-c").arg(format!("uploadpack.{allow}=false"));
    }
    cmd.args(["-c", "protocol.version=0"])
        .args(["upload-pack", "--strict", "--timeout=600"])
        .arg(&git_dir);
    Ok(cmd)
}

/// `git receive-pack` for `pooltime agent move-git receive-pack --repo <repo> <move>` on the
/// target: into its repo named `repo` (`repos`, from its config), for a move it has not heard
/// of yet (a later push would come after the unpack looked), taking only refs under
/// `refs/pooltime/incoming/<move>/` (a hook of the move's own refuses any other; the repo's own
/// hooks don't run), never deleting. Notes the repo beside the move's record ([`MARK`]), so the
/// refs go if the move never comes.
pub fn receive_pack(
    state_dir: &Path,
    repos: &BTreeMap<String, String>,
    repo: &str,
    move_id: &str,
) -> Result<std::process::Command> {
    if !record::valid_id(move_id) {
        bail!("not a move id");
    }
    let dir = state_dir.join(DIR);
    if dir.join(format!("{move_id}.json")).exists() {
        bail!("this machine has heard of move {move_id} already; its commits can't come now");
    }
    if !plain_repo_name(repo) {
        bail!("not a repo name");
    }
    let path = repos
        .get(repo)
        .with_context(|| format!("this machine has no repo named {repo}"))?;
    let git_dir = common_dir(Path::new(path))?;
    crate::fleet::tls::create_private_dir(&dir)?;
    let hooks = dir.join(format!("{move_id}.{HOOKS}"));
    crate::fleet::tls::create_private_dir(&hooks)?;
    let prefix = incoming_prefix(move_id);
    let hook = format!(
        "#!/bin/sh\n\
         # pooltime: a move's push takes only its own refs.\n\
         while read -r old new ref; do\n\
         \x20 case \"$ref\" in\n\
         \x20   {prefix}*) ;;\n\
         \x20   *) echo \"pooltime: a move's push takes only {prefix}\" >&2; exit 1 ;;\n\
         \x20 esac\n\
         done\n"
    );
    crate::fsutil::atomic_write(&hooks.join("pre-receive"), hook.as_bytes(), 0o700)
        .context("writing the move's hook")?;
    crate::fsutil::atomic_write(
        &dir.join(format!("{move_id}.{MARK}")),
        git_dir.to_string_lossy().as_bytes(),
        0o600,
    )
    .context("noting the move's push")?;
    let mut cmd = crate::fleet::git::command();
    cmd.stdin(Stdio::inherit())
        .env_remove("GIT_PROTOCOL")
        .arg("-c")
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args(["-c", "receive.denyDeletes=true"])
        .args(["-c", "receive.advertisePushOptions=false"])
        .args(["-c", "protocol.version=0"])
        .arg("receive-pack")
        .arg(&git_dir);
    Ok(cmd)
}

/// What `pooltime agent move-git probe` prints: [`PROBE_OK`] and git's version.
pub fn probe_line() -> Result<String> {
    let v = super::git_out(Path::new("."), &["--version"]).context("git is not installed here")?;
    Ok(format!("{PROBE_OK} ({v})"))
}

/// Drop move `move_id`'s incoming refs in `repo` (any it fetched or had pushed).
pub fn drop_incoming(repo: &Path, move_id: &str) {
    let prefix = incoming_prefix(move_id);
    if let Ok(refs) = super::git_out(repo, &["for-each-ref", "--format=%(refname)", &prefix]) {
        for r in refs.lines() {
            let _ = super::git_out(repo, &["update-ref", "-d", r]);
        }
    }
}

/// Undo what a source's push for move `move_id` left on this target ([`receive_pack`]): its
/// refs in the repo noted, the note and the hooks. With `refs` false only the note and the
/// hooks go (the move took the commits).
pub fn forget_push(state_dir: &Path, move_id: &str, refs: bool) {
    let dir = state_dir.join(DIR);
    let mark = dir.join(format!("{move_id}.{MARK}"));
    if refs {
        if let Ok(repo) = std::fs::read_to_string(&mark) {
            let repo = PathBuf::from(repo.trim());
            if repo.is_absolute() && repo.is_dir() {
                drop_incoming(&repo, move_id);
            }
        }
    }
    let _ = std::fs::remove_file(mark);
    let _ = std::fs::remove_dir_all(dir.join(format!("{move_id}.{HOOKS}")));
}

/// The moves a source pushed into this target for that it never heard of (`held`), noted more
/// than `older` before `now`: their refs, notes and hooks go.
pub fn orphan_pushes(
    state_dir: &Path,
    held: &dyn Fn(&str) -> bool,
    older: Duration,
    now: std::time::SystemTime,
) {
    let Ok(entries) = std::fs::read_dir(state_dir.join(DIR)) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != MARK) {
            continue;
        }
        let Some(id) = p.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !record::valid_id(id) || held(id) {
            continue;
        }
        let old = std::fs::symlink_metadata(&p)
            .and_then(|m| m.modified())
            .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > older);
        if old {
            forget_push(state_dir, id, true);
        }
    }
}

/// git with the fleet SSH of `ssh`, in `dir`: protocol v0 (the other end serves only that).
fn over_ssh(ssh: &GitSsh, dir: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::from(crate::fleet::git::command());
    cmd.arg("-C")
        .arg(dir)
        .args(["-c", "protocol.version=0"])
        .env("GIT_SSH_COMMAND", &ssh.command)
        .env("GIT_SSH_VARIANT", "ssh")
        .env("LC_ALL", "C")
        .envs(ssh.env.iter().map(|(k, v)| (k, v)))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Run `cmd` (a `what`) within `limit`: its failure says git's own words.
async fn finish(mut cmd: tokio::process::Command, what: &str, limit: Duration) -> Result<()> {
    let out = tokio::time::timeout(limit, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("{what} took over {} minutes", limit.as_secs() / 60))?
        .with_context(|| format!("running {what}"))?;
    if !out.status.success() {
        bail!(
            "{what} failed: {}",
            super::said(&String::from_utf8_lossy(&out.stderr), "")
        );
    }
    Ok(())
}

/// The pinned ref of a move, checked: `refs/pooltime/moving/<session>/<move>`.
fn checked_pin(pinned: &str, move_id: &str) -> Result<()> {
    if !pinned.starts_with("refs/pooltime/moving/")
        || !pinned.ends_with(&format!("/{move_id}"))
        || !ref_ok(pinned)
    {
        bail!("not the move's pinned ref");
    }
    Ok(())
}

/// Target: fetch move `move_id`'s pinned ref (to [`incoming_head`]) and the session's `branch`
/// (to `…/heads/<branch>`), only those, from the source's repo over fleet SSH ([`upload_pack`]
/// there), into `repo`.
pub async fn fetch_from_source(
    ssh: &GitSsh,
    repo: &Path,
    move_id: &str,
    pinned: &str,
    branch: Option<&str>,
) -> Result<()> {
    if !record::valid_id(move_id) {
        bail!("not a move id");
    }
    checked_pin(pinned, move_id)?;
    let mut specs = vec![format!("+{pinned}:{}", incoming_head(move_id))];
    if let Some(b) = branch.filter(|b| ref_ok(&format!("refs/heads/{b}"))) {
        specs.push(format!(
            "+refs/heads/{b}:{}heads/{b}",
            incoming_prefix(move_id)
        ));
    }
    let mut cmd = over_ssh(ssh, repo);
    cmd.args(["fetch", "-q", "--no-tags", "--no-write-fetch-head"])
        .arg(format!("--upload-pack={}", served(UPLOAD_PACK)))
        .arg("--")
        .arg(format!("{}:{move_id}", ssh.alias))
        .args(&specs);
    finish(cmd, "git fetch over ssh", SSH_TIMEOUT).await
}

/// Source: push move `move_id`'s pinned ref from the checkout `top` into the target's repo
/// named `repo` as [`incoming_head`], over fleet SSH ([`receive_pack`] there).
pub async fn push_to_target(
    ssh: &GitSsh,
    top: &Path,
    move_id: &str,
    pinned: &str,
    repo: &str,
) -> Result<()> {
    if !record::valid_id(move_id) {
        bail!("not a move id");
    }
    checked_pin(pinned, move_id)?;
    if !plain_repo_name(repo) {
        bail!("the target's repo has a name ssh can't pass as it is");
    }
    let mut cmd = over_ssh(ssh, top);
    cmd.args(["push", "-q", "--no-verify"])
        .arg(format!(
            "--receive-pack={} --repo {repo}",
            served(RECEIVE_PACK)
        ))
        .arg("--")
        .arg(format!("{}:{move_id}", ssh.alias))
        .arg(format!("+{pinned}:{}", incoming_head(move_id)));
    finish(cmd, "git push over ssh", SSH_TIMEOUT).await
}

/// Whether the other machine of `ssh` serves git for a move: `pooltime agent move-git probe`
/// there answers.
pub async fn probe(ssh: &GitSsh) -> Result<()> {
    let words: Vec<&str> = ssh.command.split(' ').collect();
    let mut cmd = tokio::process::Command::new(words[0]);
    cmd.args(&words[1..])
        .arg("--")
        .arg(&ssh.alias)
        .arg(served(PROBE))
        .envs(ssh.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PROBE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow::anyhow!("ssh did not answer in time"))?
        .context("running ssh")?;
    if !out.status.success() || !String::from_utf8_lossy(&out.stdout).contains(PROBE_OK) {
        let err = String::from_utf8_lossy(&out.stderr);
        if let Some(l) = err.lines().find(|l| l.starts_with("pooltime ssh:")) {
            bail!("{}", l.chars().take(300).collect::<String>());
        }
        if err.contains("move-git") || err.contains("unrecognized subcommand") {
            bail!("the pooltime there can't serve a move's commits");
        }
        bail!(
            "ssh failed{}",
            out.status
                .code()
                .map(|c| format!(" (exit {c})"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

/// The longest `git ls-remote` of the git remote may take.
const LS_REMOTE_TIMEOUT: Duration = Duration::from_secs(60);
/// The longest a push to (or a fetch from) the git remote may take.
const REMOTE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The longest a delete of a temporary branch (or a dry run) may take.
const REMOTE_SHORT: Duration = Duration::from_secs(60);
/// The longest the source may take to answer the target's ask for the commits on the git
/// remote ([`remote_push`]: `ls-remote`, then the push), with room for the answer's way through
/// the server: the target waits this long ([`super::Timing::git_answer_wait`]).
pub const ANSWER_WITHIN: Duration =
    Duration::from_secs(LS_REMOTE_TIMEOUT.as_secs() + REMOTE_TIMEOUT.as_secs() + 3 * 60);

/// git for the git remote in `dir`: never prompting, ssh in batch mode.
fn remote_git(dir: &Path) -> std::process::Command {
    let mut cmd = crate::fleet::git::command();
    cmd.arg("-C")
        .arg(dir)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        );
    }
    cmd
}

/// Run `cmd` (a `what`) for at most `limit`: its output, or its failure in git's own words.
/// Cut off, it is killed (what it started may linger, so its output isn't waited for).
fn run_for(mut cmd: std::process::Command, what: &str, limit: Duration) -> Result<String> {
    use std::io::Read;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("running {what} (is git installed?)"))?;
    let read = |p: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            if let Some(mut p) = p {
                let _ = p.read_to_end(&mut b);
            }
            b
        })
    };
    let out = read(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = read(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let began = std::time::Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().context("waiting for git")? {
            break s;
        }
        if began.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{what} took over {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    if !status.success() {
        bail!(
            "{what} failed: {}",
            super::said(&String::from_utf8_lossy(&err), "")
        );
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Run `git args…` for the remote in `dir`, for at most `limit`.
fn remote_run(dir: &Path, args: &[&str], limit: Duration) -> Result<String> {
    let mut cmd = remote_git(dir);
    cmd.args(args);
    let what = format!("git {}", args.first().copied().unwrap_or(""));
    run_for(cmd, &what, limit)
}

/// A git remote's name this agent passes to git: never one git could take for an option, nor
/// a URL (a URL from elsewhere may run a command: `--upload-pack=`, `ext::`).
pub fn remote_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && !name.contains("..")
        && !name.contains("//")
}

/// A git URL reduced to what names the repo, to compare two machines' remotes: no scheme, user
/// or port, the host in lower case, no trailing `.git` or `/`; `git@host:owner/repo`,
/// `ssh://git@host/owner/repo` and `https://host/owner/repo.git` are the same. A local path is
/// itself, made absolute.
pub fn normalised_url(url: &str) -> String {
    let u = url.trim();
    let (rest, local) = if let Some(i) = u.find("://") {
        let scheme = u[..i].to_ascii_lowercase();
        (u[i + 3..].to_owned(), scheme == "file")
    } else {
        // scp-like `[user@]host:path`: a colon before any slash.
        match (u.find(':'), u.find('/')) {
            (Some(c), slash) if c > 0 && slash.is_none_or(|s| c < s) => {
                (format!("{}/{}", &u[..c], &u[c + 1..]), false)
            }
            _ => (u.to_owned(), true),
        }
    };
    let tidy = |p: &str| {
        let p = p.trim_end_matches('/');
        let p = p.strip_suffix(".git").unwrap_or(p);
        p.trim_end_matches('/').to_owned()
    };
    if local {
        let p = Path::new(&rest);
        let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        return tidy(&p.to_string_lossy());
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest.as_str(), ""));
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = host.split_once(':').map_or(host, |(h, _)| h);
    format!("{}/{}", host.to_ascii_lowercase(), tidy(path))
}

/// The remote of `repo` (by name, from its own config) whose URL is the same repo as `url`
/// (the source's remote, [`normalised_url`]): what the target fetches the session's commits
/// from. Never `url` itself.
pub fn matching_remote(repo: &Path, url: &str) -> Option<String> {
    let want = normalised_url(url);
    if want.is_empty() || want == "/" {
        return None;
    }
    let names = super::git_out(repo, &["remote"]).ok()?;
    let mut names: Vec<&str> = names.lines().map(str::trim).collect();
    // `origin` first, when it matches.
    names.sort_by_key(|n| *n != "origin");
    names
        .into_iter()
        .filter(|n| remote_name_ok(n))
        .find_map(|n| {
            let urls = super::git_out(repo, &["remote", "get-url", "--all", n]).ok()?;
            urls.lines()
                .any(|u| normalised_url(u) == want)
                .then(|| n.to_owned())
        })
}

/// Whether `head` is on the git remote `remote` of the checkout `top`, as the remote says now
/// (`git ls-remote`, not the last fetch): a branch there (a move's temporary one aside) is at
/// it, or at a commit here that has it. An error when the remote could not be asked.
pub fn on_remote(top: &Path, head: &str, remote: &str) -> Result<bool> {
    if !remote_name_ok(remote) {
        bail!("not a remote's name");
    }
    let listed = remote_run(
        top,
        &["ls-remote", "--heads", "--", remote],
        LS_REMOTE_TIMEOUT,
    )?;
    let mut tips = Vec::new();
    for l in listed.lines() {
        let Some((sha, name)) = l.split_once('\t') else {
            continue;
        };
        if name.starts_with("refs/heads/pooltime/move/") {
            continue;
        }
        if sha == head {
            return Ok(true);
        }
        tips.push(sha.to_owned());
    }
    Ok(tips.iter().any(|t| {
        has(top, t)
            && crate::fleet::git::command()
                .arg("-C")
                .arg(top)
                .args(["merge-base", "--is-ancestor", head, t])
                .output()
                .is_ok_and(|o| o.status.success())
    }))
}

/// Whether the git remote `remote` of `top` would take move `move_id`'s temporary branch at
/// `head` (`git push --dry-run`).
pub fn push_dry_run(top: &Path, remote: &str, head: &str, move_id: &str) -> Result<()> {
    if !remote_name_ok(remote) {
        bail!("not a remote's name");
    }
    let spec = format!("{head}:refs/heads/{}", temp_branch(move_id));
    remote_run(
        top,
        &[
            "push",
            "-q",
            "--dry-run",
            "--no-verify",
            "--",
            remote,
            &spec,
        ],
        REMOTE_SHORT,
    )
    .map(drop)
}

/// A temporary branch a source pushed to a git remote, kept until it is deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pushed {
    move_id: String,
    /// The git dir it was pushed from: the repo's own (common) one, which outlives the
    /// session's worktree.
    git_dir: PathBuf,
    /// The remote's name there.
    remote: String,
}

fn ledger_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn ledger_read(path: &Path) -> Vec<Pushed> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn ledger_write(path: &Path, list: &[Pushed]) -> Result<()> {
    if list.is_empty() {
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    crate::fsutil::atomic_write(path, &serde_json::to_vec(list)?, 0o600)
        .context("keeping the list of temporary branches")
}

/// The temporary branches being pushed now, by agent folder and move: a sweep leaves their
/// ledger entries alone (the branch may land after it looked). In memory only: after a restart
/// no push is under way.
fn in_flight() -> std::sync::MutexGuard<'static, std::collections::HashSet<(PathBuf, String)>> {
    static SET: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashSet<(PathBuf, String)>>,
    > = std::sync::LazyLock::new(Default::default);
    SET.lock().unwrap_or_else(|p| p.into_inner())
}

/// Add `entry` to the ledger at `path` unless it is there (the ledger lock held).
fn ledger_add(path: &Path, entry: &Pushed) -> Result<()> {
    let mut list = ledger_read(path);
    if !list.contains(entry) {
        list.push(entry.clone());
        ledger_write(path, &list)?;
    }
    Ok(())
}

/// Push `head` of the checkout `top` to move `move_id`'s temporary branch on the git remote
/// `remote` (`--no-verify`; forced, as the branch is the move's own), noted first in the
/// agent's ledger (`state_dir`) so it is swept even if this is cut off.
pub fn push_temp(
    state_dir: &Path,
    top: &Path,
    remote: &str,
    head: &str,
    move_id: &str,
) -> Result<()> {
    push_temp_then(state_dir, top, remote, head, move_id, &|| false)
}

/// [`push_temp`], marked in flight while it runs (a [`sweep`] keeps its ledger entry), and
/// noted again once it ended, whatever came of it. When `over` then says the move is over (it
/// ended or is being given up while the push ran, its sweep maybe done already), the branch is
/// swept at once, so one that landed late doesn't stay.
pub fn push_temp_then(
    state_dir: &Path,
    top: &Path,
    remote: &str,
    head: &str,
    move_id: &str,
    over: &dyn Fn() -> bool,
) -> Result<()> {
    if !record::valid_id(move_id) {
        bail!("not a move id");
    }
    if !remote_name_ok(remote) {
        bail!("not a remote's name");
    }
    let entry = Pushed {
        move_id: move_id.to_owned(),
        git_dir: common_dir(top)?,
        remote: remote.to_owned(),
    };
    let dir = state_dir.join(DIR);
    let path = dir.join(LEDGER);
    let key = (state_dir.to_path_buf(), move_id.to_owned());
    {
        let _l = ledger_lock();
        crate::fleet::tls::create_private_dir(&dir)?;
        ledger_add(&path, &entry)?;
        in_flight().insert(key.clone());
    }
    let spec = format!("+{head}:refs/heads/{}", temp_branch(move_id));
    let pushed = remote_run(
        top,
        &["push", "-q", "--no-verify", "--", remote, &spec],
        REMOTE_TIMEOUT,
    )
    .map(drop);
    {
        let _l = ledger_lock();
        in_flight().remove(&key);
        // A sweep that ran meanwhile may have dropped it.
        if let Err(e) = ledger_add(&path, &entry) {
            tracing::warn!(move_id, "{e:#}");
        }
    }
    if over() {
        let swept = sweep(state_dir, &|m| m == move_id);
        if !swept.left.is_empty() {
            tracing::warn!(move_id, branch = %temp_branch(move_id), "a move given up while its commits were pushed: its temporary branch stays until the agent's next start");
        }
    }
    pushed
}

/// Delete move `move_id`'s temporary branch on the git remote named `remote` of `dir`: done
/// too when it is gone already.
pub fn delete_temp(dir: &Path, remote: &str, move_id: &str) -> Result<()> {
    if !remote_name_ok(remote) {
        bail!("not a remote's name");
    }
    let spec = format!(":refs/heads/{}", temp_branch(move_id));
    match remote_run(
        dir,
        &["push", "-q", "--no-verify", "--", remote, &spec],
        REMOTE_SHORT,
    ) {
        Err(e) if format!("{e:#}").contains("remote ref does not exist") => Ok(()),
        r => r.map(drop),
    }
}

/// What a [`sweep`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// How many temporary branches went.
    pub gone: usize,
    /// The moves whose temporary branch is still there (it could not be deleted now): kept in
    /// the ledger for the next sweep.
    pub left: Vec<String>,
}

/// Delete the temporary branches this agent (`state_dir`) pushed for the moves `done` says
/// are over, dropping them from its ledger once deleted; one that can't be deleted now (its
/// remote can't be reached, its repo is gone) stays for the next sweep.
pub fn sweep(state_dir: &Path, done: &dyn Fn(&str) -> bool) -> Swept {
    let path = state_dir.join(DIR).join(LEDGER);
    let list = {
        let _l = ledger_lock();
        ledger_read(&path)
    };
    let mut swept = Swept::default();
    let mut gone = Vec::new();
    let pushing = |p: &Pushed| in_flight().contains(&(state_dir.to_path_buf(), p.move_id.clone()));
    for p in list.iter().filter(|p| done(&p.move_id)) {
        if pushing(p) {
            // Its push sweeps it once it ends, if the move is over by then.
            tracing::info!(move_id = %p.move_id, "a move's temporary branch is being pushed: swept once the push ends");
            continue;
        }
        let deleted = if p.git_dir.is_dir() {
            delete_temp(&p.git_dir, &p.remote, &p.move_id)
        } else {
            Err(anyhow::anyhow!("the repo it was pushed from is gone"))
        };
        match deleted {
            Ok(()) => gone.push(p.clone()),
            Err(e) => {
                tracing::warn!(move_id = %p.move_id, branch = %temp_branch(&p.move_id), "a move's temporary branch on the git remote could not be deleted (tried again later): {e:#}");
                swept.left.push(p.move_id.clone());
            }
        }
    }
    swept.gone = gone.len();
    if !gone.is_empty() {
        let _l = ledger_lock();
        let mut now = ledger_read(&path);
        // One pushed again since it was deleted stays.
        now.retain(|p| !gone.contains(p) || pushing(p));
        if let Err(e) = ledger_write(&path, &now) {
            tracing::warn!("{e:#}");
        }
    }
    swept
}

/// Source: whether the session's commit `head` is on the git remote of `top` (its branch's,
/// else `origin`), as the remote says now ([`on_remote`]): not when it can't be asked.
pub fn seen_on_remote(top: &Path, head: &str, branch: Option<&str>) -> bool {
    let remote = super::git::remote_of(top, branch);
    match on_remote(top, head, &remote) {
        Ok(on) => on,
        Err(e) => {
            tracing::info!("the git remote could not say it has the session's commit: {e:#}");
            false
        }
    }
}

/// Where the session's commits are besides the source's repo, once the pack is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    /// On the git remote, as `git ls-remote` showed ([`seen_on_remote`]).
    pub seen: bool,
    /// In the pack's bundle (the safety net).
    pub in_pack: bool,
}

/// The source's part once the pack is made: send the commits pinned in `code` (the checkout
/// it was read from) as `plan` says. Nothing goes to the git remote while the fleet carries
/// them (over ssh, or in the pack's bundle): only when the pack could not carry them and ssh
/// is no way. What it did, for the owner.
#[allow(clippy::too_many_arguments)]
pub async fn send(
    ship: Option<&Ship>,
    ssh_dir: &Path,
    state_dir: &Path,
    to: &str,
    move_id: &str,
    code: &CodeState,
    top: &Path,
    plan: &crate::fleet::proto::GitPlan,
    carried: Carried,
    over: Box<dyn Fn() -> bool + Send>,
) -> String {
    let in_pack = if carried.in_pack {
        "; they are in the pack too"
    } else {
        ""
    };
    let Some(pinned) = code.wip_ref.clone() else {
        return "the commits go in the pack".into();
    };
    let mut why = Vec::new();
    match plan.way {
        GitWay::Fetch | GitWay::Unknown => {
            return format!("{to} fetches the commits from here over ssh{in_pack}")
        }
        GitWay::Push => {
            let pushed = async {
                let ship = ship.context("ssh is not set up here")?;
                let repo = plan
                    .repo
                    .as_deref()
                    .context("the target's repo is not known")?;
                let ssh = ship.git_ssh(ssh_dir, to).await?;
                push_to_target(&ssh, top, move_id, &pinned, repo).await
            }
            .await;
            let _ = std::fs::remove_dir_all(ssh_dir);
            match pushed {
                Ok(()) => return format!("commits pushed to {to} over ssh"),
                Err(e) => {
                    tracing::warn!(move_id, error = %format!("{e:#}"), "pushing a move's commits over ssh");
                    why.push(super::server_note(&format!("{e:#}")));
                }
            }
        }
        _ => {}
    }
    let said = |w: &str, why: &[String]| {
        if why.is_empty() {
            w.to_owned()
        } else {
            format!("{w} ({})", why.join("; "))
        }
    };
    if carried.seen {
        return said("the commits are on the git remote already", &why);
    }
    if carried.in_pack {
        return said("the commits go in the pack", &why);
    }
    // The pack could not carry them, and ssh is no way: the git remote.
    let (t, s, head, mid) = (
        top.to_path_buf(),
        state_dir.to_path_buf(),
        code.head.clone(),
        move_id.to_owned(),
    );
    let branch = code.branch.clone();
    let pushed = tokio::task::spawn_blocking(move || {
        let remote = super::git::remote_of(&t, branch.as_deref());
        push_temp_then(&s, &t, &remote, &head, &mid, &*over)
    })
    .await
    .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")));
    match pushed {
        Ok(()) => said(
            "commits pushed to a temporary branch on the git remote (deleted after the move; \
             they did not fit the pack)",
            &why,
        ),
        Err(e) => {
            tracing::warn!(move_id, error = %format!("{e:#}"), "pushing a move's commits to the git remote");
            why.push(super::server_note(&format!("{e:#}")));
            said("the commits could not be sent", &why)
        }
    }
}

/// Source: the target asked for the commits on the git remote ([`crate::fleet::proto::Command::MoveGitPush`]):
/// the session's commit `head` (of `top`, on `branch`) is there already, else it is pushed to
/// the move's temporary branch (commits only, never the work in progress).
pub fn remote_push(
    state_dir: &Path,
    top: &Path,
    head: &str,
    branch: Option<&str>,
    move_id: &str,
    over: &dyn Fn() -> bool,
) -> GitPushed {
    if seen_on_remote(top, head, branch) {
        return GitPushed {
            how: GitRemote::OnRemote,
            note: None,
        };
    }
    let remote = super::git::remote_of(top, branch);
    match push_temp_then(state_dir, top, &remote, head, move_id, over) {
        Ok(()) => GitPushed {
            how: GitRemote::Pushed,
            note: None,
        },
        Err(e) => {
            tracing::warn!(move_id, error = %format!("{e:#}"), "pushing a move's commits to the git remote, asked by the target");
            GitPushed {
                how: GitRemote::Failed,
                note: Some(super::server_note(&format!("{e:#}"))),
            }
        }
    }
}

/// Whether `repo` has the commit `c`.
fn has(repo: &Path, c: &str) -> bool {
    super::git_out(repo, &["cat-file", "-e", &format!("{c}^{{commit}}")]).is_ok()
}

/// What the target needs to bring a move's commits.
pub struct Bring<'a> {
    /// The repo they go in.
    pub repo: &'a Path,
    pub move_id: &'a str,
    /// The session's code as the source read it (its pinned ref in `wip_ref`).
    pub code: &'a CodeState,
    /// The way the source was asked to send them first.
    pub way: GitWay,
    /// The source machine.
    pub from: &'a str,
    /// Where the SSH config for the fetch is written.
    pub ssh_dir: &'a Path,
    /// Where the pack's bundle of the commits is, if it has one.
    pub bundle: &'a Path,
}

/// How far [`bring`] got.
#[derive(Debug)]
pub enum Brought {
    /// The commits are here (how).
    Here(String),
    /// Not yet: the source is to be asked to put them on the git remote ([`after_asking`]).
    Ask,
}

/// The session's commits are in the repo (the work in progress comes in the pack).
fn head_here(b: &Bring<'_>) -> bool {
    has(b.repo, &b.code.head)
}

/// The target's remote that is the source's ([`matching_remote`]); none when the source had
/// none, or no remote here is the same repo.
fn our_remote(b: &Bring<'_>) -> Option<String> {
    b.code
        .remote_url
        .as_deref()
        .and_then(|u| matching_remote(b.repo, u))
}

/// Fetch move `b`'s temporary branch (into [`incoming_prefix`]`remote`), else what `remote`
/// has: whether the temporary branch was fetched.
async fn from_remote(b: &Bring<'_>, remote: &str, why: &mut Vec<String>) -> Result<bool> {
    let (r, mid, name) = (
        b.repo.to_path_buf(),
        b.move_id.to_owned(),
        remote.to_owned(),
    );
    let temp = tokio::task::spawn_blocking(move || {
        let spec = format!(
            "+refs/heads/{}:{}remote",
            temp_branch(&mid),
            incoming_prefix(&mid)
        );
        remote_run(
            &r,
            &[
                "fetch",
                "-q",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                &name,
                &spec,
            ],
            REMOTE_TIMEOUT,
        )
    })
    .await?;
    match temp {
        Ok(_) if head_here(b) => return Ok(true),
        Ok(_) => {}
        Err(e) => {
            tracing::info!(move_id = %b.move_id, "no temporary branch on the git remote: {e:#}")
        }
    }
    if !head_here(b) {
        if let Err(e) = crate::fleet::agent::clone::fetch_remote(b.repo, remote).await {
            why.push(super::server_note(&format!(
                "fetching from the git remote: {e:#}"
            )));
        }
    }
    Ok(false)
}

/// Whether the pack's bundle holds the session's commit and applies to `b.repo` (it has the
/// commits the bundle is cut at).
fn bundle_applies(b: &Bring<'_>) -> bool {
    let Some(path) = b.bundle.to_str() else {
        return false;
    };
    std::fs::symlink_metadata(b.bundle).is_ok()
        && super::git_out(b.repo, &["bundle", "list-heads", path])
            .is_ok_and(|h| h.lines().any(|l| l.starts_with(&b.code.head)))
        && super::git_out(b.repo, &["bundle", "verify", "-q", path]).is_ok()
}

/// Target: get the session's commits into `b.repo` (under [`incoming_prefix`]), the fleet
/// first: there already (the source pushed them, or the repo has them), else fetched from the
/// source over fleet SSH (unless the check found no way but the pack), else the pack's bundle
/// (the commits it is cut at fetched from the git remote first when they are missing). Then the
/// git remote, through the target's own remote that is the source's ([`matching_remote`]): the
/// move's temporary branch, else the remote's branches. [`Brought::Ask`] when they are still
/// missing and the source may yet put them there; then [`after_asking`].
pub async fn bring(b: &Bring<'_>, ship: Option<&Ship>) -> Result<Brought> {
    let id = b.move_id;
    let mut why: Vec<String> = Vec::new();
    if head_here(b) {
        return finish_bring(b, "the commits were here already".into(), None).await;
    }
    if matches!(b.way, GitWay::Fetch | GitWay::Unknown) {
        let fetched = async {
            let ship = ship.context("ssh is not set up here")?;
            let pinned = b
                .code
                .wip_ref
                .as_deref()
                .context("the commits are not pinned")?;
            let ssh = ship.git_ssh(b.ssh_dir, b.from).await?;
            fetch_from_source(&ssh, b.repo, id, pinned, b.code.branch.as_deref()).await
        }
        .await;
        let _ = std::fs::remove_dir_all(b.ssh_dir);
        match fetched {
            Ok(()) => {
                return finish_bring(b, format!("fetched from {} over ssh", b.from), None).await
            }
            Err(e) => {
                tracing::warn!(move_id = %id, error = %format!("{e:#}"), "fetching a move's commits over ssh");
                why.push(super::server_note(&format!("{e:#}")));
            }
        }
    }
    let remote = our_remote(b);
    let in_pack = std::fs::symlink_metadata(b.bundle).is_ok()
        && super::git_out(
            b.repo,
            &["bundle", "list-heads", &b.bundle.to_string_lossy()],
        )
        .is_ok_and(|h| h.lines().any(|l| l.starts_with(&b.code.head)));
    if in_pack {
        if bundle_applies(b) {
            return Ok(Brought::Here("in the pack's bundle".into()));
        }
        // The commits it is cut at may be on the remote (fetching publishes nothing).
        if let Some(remote) = remote.as_deref() {
            if let Err(e) = crate::fleet::agent::clone::fetch_remote(b.repo, remote).await {
                tracing::info!(move_id = %id, "fetching the pack's bundle's base: {e:#}");
            }
            if head_here(b) {
                return finish_bring(b, "fetched from the git remote".into(), None).await;
            }
            if bundle_applies(b) {
                return Ok(Brought::Here(
                    "in the pack's bundle, its base fetched from the git remote".into(),
                ));
            }
        }
        why.push("the pack's bundle does not apply here".into());
    }
    let Some(remote) = remote else {
        why.push("no git remote here is the source's".into());
        return Err(not_come(&why));
    };
    let temp = from_remote(b, &remote, &mut why).await?;
    if head_here(b) {
        let how = if temp {
            "fetched from the git remote's temporary branch"
        } else {
            "fetched from the git remote"
        };
        return finish_bring(b, how.into(), temp.then_some(&remote)).await;
    }
    // The check found the source can't push there: asking is no use.
    if b.way == GitWay::Pack {
        return Err(not_come(&why));
    }
    Ok(Brought::Ask)
}

/// Target: [`bring`] again once the source answered (`answer`; `None`: no answer in time):
/// from the git remote when it put them there.
pub async fn after_asking(b: &Bring<'_>, answer: Option<&GitPushed>) -> Result<String> {
    let mut why: Vec<String> = Vec::new();
    match answer {
        Some(a) if matches!(a.how, GitRemote::Pushed | GitRemote::OnRemote) => {
            if let Some(remote) = our_remote(b) {
                let temp = from_remote(b, &remote, &mut why).await?;
                if head_here(b) {
                    let how = if temp {
                        "fetched from the git remote's temporary branch, pushed when asked"
                    } else {
                        "fetched from the git remote"
                    };
                    return match finish_bring(b, how.into(), temp.then_some(&remote)).await? {
                        Brought::Here(h) => Ok(h),
                        Brought::Ask => unreachable!("finish_bring brings"),
                    };
                }
            }
        }
        Some(a) => why.extend(a.note.clone()),
        None => why.push(format!("{} did not answer in time", b.from)),
    }
    Err(not_come(&why))
}

/// The commits came by no way (`why`).
fn not_come(why: &[String]) -> anyhow::Error {
    let why = if why.is_empty() {
        String::new()
    } else {
        format!(" ({})", why.join("; "))
    };
    anyhow::anyhow!("the session's commits did not come{why}")
}

/// The commits are here: kept referenced until the move is over (an earlier try's refs may
/// have gone), and the temporary branch fetched from `temp` (a remote's name) deleted there.
async fn finish_bring(b: &Bring<'_>, how: String, temp: Option<&str>) -> Result<Brought> {
    let head_ref = incoming_head(b.move_id);
    if super::git_out(b.repo, &["rev-parse", "--verify", "--quiet", &head_ref]).is_err() {
        super::git_out(b.repo, &["update-ref", &head_ref, &b.code.head])?;
    }
    if let Some(remote) = temp {
        let (r, mid, remote) = (
            b.repo.to_path_buf(),
            b.move_id.to_owned(),
            remote.to_owned(),
        );
        let deleted = tokio::task::spawn_blocking(move || delete_temp(&r, &remote, &mid)).await?;
        if let Err(e) = deleted {
            tracing::warn!(move_id = %b.move_id, "deleting the move's temporary branch (its source sweeps it later): {e:#}");
        }
    }
    Ok(Brought::Here(how))
}

/// The check's finding of how the commits would go from `from` to `to` over `routes`: `fetch`,
/// the target's ssh to the source (`None`: not tried), and the source's [`GitSurvey`] (`None`:
/// it could not say). Never blocks: with no git way, the commits go in the pack.
pub fn way_finding(
    from: &str,
    to: &str,
    routes: GitRoutes,
    fetch: Option<&Result<(), String>>,
    survey: Option<&GitSurvey>,
) -> CheckFinding {
    let mut why: Vec<String> = Vec::new();
    match fetch {
        Some(Ok(())) if routes.fetch => {
            return CheckFinding::git_way(
                GitWay::Fetch,
                format!("git: {to} fetches the session's commits from {from} over ssh"),
            )
        }
        Some(Err(e)) => why.push(format!("{to} can't reach {from} over ssh: {e}")),
        _ if !routes.fetch => why.push(format!("{from} takes no shells from {to}")),
        _ => {}
    }
    let Some(s) = survey else {
        return CheckFinding::note(
            CheckKind::GitPath,
            format!(
                "git: not checked how the session's commits go ({from} could not say); the move \
                 tries ssh, then the pack, then the git remote"
            ),
        );
    };
    let because = |w: &[String]| {
        if w.is_empty() {
            String::new()
        } else {
            format!(" ({})", w.join("; "))
        }
    };
    match s.push_ssh {
        Some(true) if routes.push => {
            return CheckFinding::git_way(
                GitWay::Push,
                format!(
                    "git: {from} pushes the session's commits to {to} over ssh{}",
                    because(&why)
                ),
            )
        }
        Some(false) => why.push(format!("{from} can't reach {to} over ssh")),
        _ if !routes.push => why.push(format!(
            "{to} takes no shells from {from}, or lacks the repo"
        )),
        _ => {}
    }
    why.extend(s.why.iter().cloned());
    if s.on_remote {
        return CheckFinding::git_way(
            GitWay::Remote,
            format!(
                "git: the session's commit is on the git remote already; {to} fetches it from \
                 there{}",
                because(&why)
            ),
        );
    }
    if s.remote_push == Some(true) {
        return CheckFinding::git_way(
            GitWay::Remote,
            format!(
                "git: {from} pushes the session's commits to a temporary branch on the git \
                 remote (deleted after the move; the uncommitted work goes with the move's \
                 files){}",
                because(&why)
            ),
        );
    }
    CheckFinding::git_way(
        GitWay::Pack,
        format!(
            "git: the session's commits will go in the pack{}; to send them with git, push \
             them, or let the machines take shells from each other",
            because(&why)
        ),
    )
}

#[cfg(test)]
pub(crate) mod tests;
