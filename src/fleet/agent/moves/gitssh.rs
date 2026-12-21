//! A moved session's commits with git ([`crate::fleet::proto::capability::MOVE_GIT_SSH`]),
//! instead of a `git bundle` in the pack:
//!
//! - The source pins the session's commit (its work-in-progress commit, else HEAD) in
//!   `refs/pooltime/moving/<session>/<move>` ([`super::git::pin`]); the pack carries only the
//!   work-in-progress commit ([`super::git::bundle_wip`]), never through a shared remote.
//! - First ([`GitWay::Fetch`]): the target fetches that ref and the session's branch, and only
//!   those, from the source's repo over fleet SSH ([`fetch_from_source`]), the way rsync reaches
//!   the other agent ([`super::ship`]): the move's own SSH config, through the fleet server. On
//!   the source, `pooltime agent move-git upload-pack <move>` serves only those two refs of a
//!   move it is the source of, while the move waits for the target ([`upload_pack`]).
//! - Second ([`GitWay::Push`]): the source pushes the pinned ref into the target's repo as
//!   `refs/pooltime/incoming/<move>/head` ([`push_to_target`]); the target's
//!   `pooltime agent move-git receive-pack` takes only refs under that prefix, into a repo it
//!   has by name, for a move it has not heard of yet ([`receive_pack`]).
//! - Last ([`GitWay::Remote`]): the git remote. No push when the session's commit is there
//!   already ([`on_remote`]); else the source pushes the commits (never the work in progress)
//!   to a temporary branch `pooltime/move/<move id>` with `--no-verify` ([`push_temp`]), noted
//!   in a ledger so it is swept once the move is over ([`sweep`]); the target deletes it once
//!   it has fetched and checked the commits ([`bring`]).
//! - When no way works at the source, the pack carries the commits in a bundle, as for an
//!   older agent.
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
use crate::fleet::proto::{CheckFinding, CheckKind, GitRoutes, GitSurvey, GitWay};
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

/// git for the git remote in `dir`: never prompting, ssh in batch mode.
fn remote_git(dir: &Path) -> std::process::Command {
    let mut cmd = crate::fleet::git::command();
    cmd.arg("-C").arg(dir).env("LC_ALL", "C");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env(
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=15",
        );
    }
    cmd
}

/// Run `git args…` for the remote in `dir`.
fn remote_run(dir: &Path, args: &[&str]) -> Result<()> {
    let out = remote_git(dir)
        .args(args)
        .output()
        .context("running git (is git installed?)")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            super::said(&String::from_utf8_lossy(&out.stderr), "")
        );
    }
    Ok(())
}

/// Whether `head` is on the git remote `remote` of the checkout `top` already, as its last
/// fetch saw it: held by one of its remote-tracking branches (a move's temporary branch
/// doesn't count).
pub fn on_remote(top: &Path, head: &str, remote: &str) -> bool {
    let exclude = format!("--exclude={remote}/pooltime/move/*");
    let remotes = format!("--remotes={remote}");
    let out = remote_git(top)
        .args(["rev-list", "-n1", head, "--not", &exclude, &remotes])
        .output();
    let any = super::git_out(
        top,
        &[
            "for-each-ref",
            "--count=1",
            &format!("refs/remotes/{remote}/"),
        ],
    )
    .is_ok_and(|o| !o.is_empty());
    any && out.is_ok_and(|o| o.status.success() && o.stdout.iter().all(u8::is_ascii_whitespace))
}

/// Whether the git remote `remote` of `top` would take move `move_id`'s temporary branch at
/// `head` (`git push --dry-run`).
pub fn push_dry_run(top: &Path, remote: &str, head: &str, move_id: &str) -> Result<()> {
    let spec = format!("{head}:refs/heads/{}", temp_branch(move_id));
    remote_run(
        top,
        &["push", "-q", "--dry-run", "--no-verify", remote, &spec],
    )
}

/// A temporary branch a source pushed to a git remote, kept until it is deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Pushed {
    move_id: String,
    /// The checkout it was pushed from.
    top: PathBuf,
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
    if !record::valid_id(move_id) {
        bail!("not a move id");
    }
    {
        let _l = ledger_lock();
        let dir = state_dir.join(DIR);
        crate::fleet::tls::create_private_dir(&dir)?;
        let path = dir.join(LEDGER);
        let mut list = ledger_read(&path);
        let entry = Pushed {
            move_id: move_id.to_owned(),
            top: top.to_path_buf(),
            remote: remote.to_owned(),
        };
        if !list.contains(&entry) {
            list.push(entry);
            ledger_write(&path, &list)?;
        }
    }
    let spec = format!("+{head}:refs/heads/{}", temp_branch(move_id));
    remote_run(top, &["push", "-q", "--no-verify", remote, &spec])
}

/// Delete move `move_id`'s temporary branch on the git remote `remote` (a name or URL) from
/// `dir`: done too when it is gone already.
pub fn delete_temp(dir: &Path, remote: &str, move_id: &str) -> Result<()> {
    let spec = format!(":refs/heads/{}", temp_branch(move_id));
    match remote_run(dir, &["push", "-q", "--no-verify", remote, &spec]) {
        Err(e) if format!("{e:#}").contains("remote ref does not exist") => Ok(()),
        r => r,
    }
}

/// Delete the temporary branches this agent (`state_dir`) pushed for the moves `done` says
/// are over, dropping them from its ledger; one that can't be deleted now stays for the next
/// sweep (one whose checkout went is dropped). How many went.
pub fn sweep(state_dir: &Path, done: &dyn Fn(&str) -> bool) -> usize {
    let path = state_dir.join(DIR).join(LEDGER);
    let list = {
        let _l = ledger_lock();
        ledger_read(&path)
    };
    let mut gone = Vec::new();
    for p in list.iter().filter(|p| done(&p.move_id)) {
        if !p.top.is_dir() {
            tracing::warn!(move_id = %p.move_id, "a move's temporary branch can't be deleted: its checkout is gone");
            gone.push(p.clone());
            continue;
        }
        match delete_temp(&p.top, &p.remote, &p.move_id) {
            Ok(()) => gone.push(p.clone()),
            Err(e) => {
                tracing::info!(move_id = %p.move_id, "deleting a move's temporary branch: {e:#}")
            }
        }
    }
    if !gone.is_empty() {
        let _l = ledger_lock();
        let mut now = ledger_read(&path);
        now.retain(|p| !gone.contains(p));
        if let Err(e) = ledger_write(&path, &now) {
            tracing::warn!("{e:#}");
        }
    }
    gone.len()
}

/// The source's part once the pack is made: send the commits pinned in `code` (the checkout
/// it was read from) as `way` says, falling back to the git remote. What it did, for the
/// owner; an error when no way worked (the commits then go in the pack's bundle).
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
) -> Result<String> {
    let pinned = code.wip_ref.clone().context("the commits are not pinned")?;
    let mut why = Vec::new();
    match plan.way {
        GitWay::Fetch => return Ok(format!("{to} fetches the commits from here over ssh")),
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
                Ok(()) => return Ok(format!("commits pushed to {to} over ssh")),
                Err(e) => {
                    tracing::warn!(move_id, error = %format!("{e:#}"), "pushing a move's commits over ssh");
                    why.push(super::server_note(&format!("{e:#}")));
                }
            }
        }
        _ => {}
    }
    let (t, s, head, mid) = (
        top.to_path_buf(),
        state_dir.to_path_buf(),
        code.head.clone(),
        move_id.to_owned(),
    );
    let branch = code.branch.clone();
    let remote = tokio::task::spawn_blocking(move || -> Result<bool> {
        let remote = super::git::remote_of(&t, branch.as_deref());
        if on_remote(&t, &head, &remote) {
            return Ok(false);
        }
        push_temp(&s, &t, &remote, &head, &mid)?;
        Ok(true)
    })
    .await?;
    let said = |w: &str| {
        if why.is_empty() {
            w.to_owned()
        } else {
            format!("{w} ({})", why.join("; "))
        }
    };
    match remote {
        Ok(false) => Ok(said("the commits are on the git remote already")),
        Ok(true) => Ok(said(
            "commits pushed to a temporary branch on the git remote (deleted after the move)",
        )),
        Err(e) => {
            tracing::warn!(move_id, error = %format!("{e:#}"), "pushing a move's commits to the git remote");
            why.push(super::server_note(&format!("{e:#}")));
            bail!("{}", why.join("; "))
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
}

/// Target: get the session's commits into `b.repo` (under [`incoming_prefix`]): there already
/// (the source pushed them, or the repo has them), else fetched from the source over fleet SSH
/// (when that is the way), else from the git remote (the move's temporary branch, else the
/// repo's own fetch). Checked by the session's HEAD being there; a temporary branch fetched is
/// then deleted on the remote. What it did, for the log.
pub async fn bring(b: &Bring<'_>, ship: Option<&Ship>) -> Result<String> {
    let (repo, id, code) = (b.repo, b.move_id, b.code);
    let ready =
        |repo: &Path| has(repo, &code.head) && code.wip.as_deref().is_none_or(|w| has(repo, w));
    let mut why: Vec<String> = Vec::new();
    let mut how = "the commits were here already".to_owned();
    if !ready(repo) && b.way == GitWay::Fetch {
        let fetched = async {
            let ship = ship.context("ssh is not set up here")?;
            let pinned = code
                .wip_ref
                .as_deref()
                .context("the commits are not pinned")?;
            let ssh = ship.git_ssh(b.ssh_dir, b.from).await?;
            fetch_from_source(&ssh, repo, id, pinned, code.branch.as_deref()).await
        }
        .await;
        let _ = std::fs::remove_dir_all(b.ssh_dir);
        match fetched {
            Ok(()) => how = format!("fetched from {} over ssh", b.from),
            Err(e) => {
                tracing::warn!(move_id = %id, error = %format!("{e:#}"), "fetching a move's commits over ssh");
                why.push(super::server_note(&format!("{e:#}")));
            }
        }
    }
    let mut fetched_temp = false;
    let url = code.remote_url.clone();
    if !has(repo, &code.head) {
        if let Some(url) = url.clone() {
            let (r, mid) = (repo.to_path_buf(), id.to_owned());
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
                        &url,
                        &spec,
                    ],
                )
            })
            .await?;
            match temp {
                Ok(()) => {
                    fetched_temp = true;
                    how = "fetched from the git remote's temporary branch".into();
                }
                Err(e) => {
                    tracing::info!(move_id = %id, "no temporary branch on the git remote: {e:#}")
                }
            }
        }
    }
    if !has(repo, &code.head) {
        match crate::fleet::agent::clone::fetch(repo).await {
            Ok(()) => how = "fetched from the git remote".into(),
            Err(e) => why.push(super::server_note(&format!(
                "fetching from the git remote: {e:#}"
            ))),
        }
    }
    if !has(repo, &code.head) {
        let why = if why.is_empty() {
            String::new()
        } else {
            format!(" ({})", why.join("; "))
        };
        bail!("the session's commits did not come{why}");
    }
    // Kept referenced until the move is over (an earlier try's refs may have gone).
    let head_ref = incoming_head(id);
    if super::git_out(repo, &["rev-parse", "--verify", "--quiet", &head_ref]).is_err() {
        super::git_out(repo, &["update-ref", &head_ref, &code.head])?;
    }
    if fetched_temp {
        let (r, mid, url) = (repo.to_path_buf(), id.to_owned(), url.unwrap_or_default());
        let deleted = tokio::task::spawn_blocking(move || delete_temp(&r, &url, &mid)).await?;
        if let Err(e) = deleted {
            tracing::warn!(move_id = %id, "deleting the move's temporary branch (its source sweeps it later): {e:#}");
        }
    }
    Ok(how)
}

/// The check's finding of how the commits would go from `from` to `to` over `routes`: `fetch`,
/// the target's ssh to the source (`None`: not tried), and the source's [`GitSurvey`] (`None`:
/// it could not say). Blocks only when no way works and the commit is not on the remote.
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
                 tries ssh, then the git remote"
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
    let mut f = CheckFinding::block(
        CheckKind::GitPath,
        format!(
            "git: no way for the session's commits{}: push them, or let the machines take \
             shells from each other",
            because(&why)
        ),
    );
    f.way = None;
    f
}

#[cfg(test)]
pub(crate) mod tests;
