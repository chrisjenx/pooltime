//! The target's side of a move: download the pack, put the session's code in a new worktree of
//! the repo (cloned first when missing), its ignored files, conversation and durable crons
//! beside it, and trust the folder ([`unpack`]), without starting anything; once the server
//! committed the move, resume the session there and check its schedules came back ([`go`]);
//! or, before it started, undo all of it ([`abort`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::pack::Manifest;
use super::{clean_rel, conversation, crons, git, git_out, home, pack, transfer};
use super::{AgentMove, MoveCtx, MoveProfile};
use crate::fleet::agent::{clone, trust};
use crate::fleet::proto::{valid_github_project, MoveSide, MoveStep, PackRef};

/// How long no peers stand-in is made for a session resumed here (it is local by then).
const STANDIN_HOLD: std::time::Duration = std::time::Duration::from_secs(120);
/// How long the resume waits for a stopped stand-in of the session to go.
const STANDIN_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// What the note says when a session's schedules did not come back.
pub const NOT_RESTORED: &str = "schedule not restored";

/// How often a clone's elapsed time is written into the move's detail.
const CLONE_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

/// [`crate::fleet::proto::Command::MoveUnpack`], kept beside the record while the target
/// unpacks (a restarted agent carries on with it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UnpackCmd {
    pub move_id: String,
    pub session_id: String,
    pub from: String,
    pub pack: PackRef,
    pub name: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub clone: Option<String>,
}

/// The target's steps while it gets the session ready.
pub fn unpacking(s: MoveStep) -> bool {
    matches!(
        s,
        MoveStep::Requested | MoveStep::Downloading | MoveStep::Cloning | MoveStep::Unpacking
    )
}

/// The session's job here: the first eight characters of its id (Claude Code keeps it on a
/// resume).
fn job_of(session_id: &str) -> Result<String> {
    session_id
        .get(..8)
        .filter(|j| crate::fleet::claude::jobfiles::valid_job_id(j))
        .map(str::to_owned)
        .context("not a session id")
}

/// `MoveUnpack`: get the session ready here in the background. A move this agent is past
/// unpacking for is reported again; one it gave up is refused.
pub fn unpack(ctx: &Arc<MoveCtx>, cmd: UnpackCmd) -> Result<()> {
    match ctx.moves.get(&cmd.move_id) {
        Some(r) if r.side != MoveSide::Target => {
            ctx.report_again();
            bail!("this machine is not the move's target")
        }
        Some(r) if unpacking(r.step) => {
            if !ctx.driving(&r.id) {
                carry_on(ctx, cmd);
            }
            ctx.report_again();
            Ok(())
        }
        Some(r) if matches!(r.step, MoveStep::Aborted | MoveStep::Failed) => {
            ctx.report_again();
            bail!("the move already ended here")
        }
        Some(_) => {
            ctx.report_again();
            Ok(())
        }
        None => {
            let mut rec =
                AgentMove::new(&cmd.move_id, &cmd.session_id, MoveSide::Target, &cmd.from);
            rec.profile = cmd.profile.clone();
            let job = job_of(&cmd.session_id);
            let prof = ctx.profile(cmd.profile.as_deref());
            if let (Ok(job), Ok(_)) = (&job, &prof) {
                rec.job_id = Some(job.clone());
                ctx.save(&mut rec)?;
                carry_on(ctx, cmd);
                return Ok(());
            }
            let e = job.err().or(prof.err()).expect("one failed");
            rec.step = MoveStep::Failed;
            rec.error = Some(format!("{e:#}"));
            ctx.save(&mut rec)?;
            Err(e)
        }
    }
}

fn carry_on(ctx: &Arc<MoveCtx>, cmd: UnpackCmd) {
    let (c, id) = (ctx.clone(), cmd.move_id.clone());
    ctx.spawn(&id, async move { unpack_drive(&c, cmd).await });
}

async fn unpack_drive(ctx: &MoveCtx, cmd: UnpackCmd) {
    let Some(mut rec) = ctx.moves.get(&cmd.move_id) else {
        return;
    };
    let res = match ctx.profile(rec.profile.as_deref()) {
        Ok(p) => {
            let p = p.clone();
            unpack_steps(ctx, &p, &mut rec, &cmd).await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = res {
        let what = match rec.step {
            MoveStep::Downloading => "downloading the pack",
            MoveStep::Cloning => "cloning the repo",
            _ => "unpacking",
        };
        tracing::warn!(move_id = %rec.id, step = what, error = %format!("{e:#}"), "a move's unpack failed");
        undo(ctx, &mut rec);
        rec.step = MoveStep::Failed;
        rec.detail = None;
        rec.error = Some(format!("{what} failed on {}: {e:#}", ctx.machine));
        if let Err(e) = ctx.save(&mut rec) {
            tracing::warn!(move_id = %rec.id, "{e:#}");
        }
    }
}

/// Write `value` as JSON to `path` (0600).
fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    crate::fsutil::atomic_write(path, &bytes, 0o600)
        .with_context(|| format!("writing {}", path.display()))
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn unpack_steps(
    ctx: &MoveCtx,
    prof: &MoveProfile,
    rec: &mut AgentMove,
    cmd: &UnpackCmd,
) -> Result<()> {
    let id = rec.id.clone();
    let sid = rec.session_id.clone();
    let (dir, pack_file, mpath) = (
        ctx.file(&id, "d"),
        ctx.file(&id, "pack"),
        ctx.file(&id, "manifest.json"),
    );
    crate::fleet::tls::create_private_dir(&ctx.state_dir.join(super::DIR))?;
    write_json(&ctx.file(&id, "unpack.json"), cmd)?;

    // The pack, read into `dir`; its manifest kept beside it once it is whole.
    let manifest: Manifest = if mpath.is_file() && dir.is_dir() {
        read_json(&mpath)?
    } else {
        rec.step = MoveStep::Downloading;
        rec.detail = None;
        ctx.save(rec)?;
        if !pack_file.is_file() {
            let mut last = std::time::Instant::now();
            let mut progress = |done: u64, total: u64| {
                if last.elapsed() >= super::source::PROGRESS_EVERY {
                    last = std::time::Instant::now();
                    rec.detail = Some(format!("downloading {}", transfer::percent(done, total)));
                    let _ = ctx.save(rec);
                }
            };
            transfer::download_pack(&ctx.link, &cmd.pack, &pack_file, &mut progress).await?;
            rec.detail = None;
        }
        rec.step = MoveStep::Unpacking;
        ctx.save(rec)?;
        let _ = std::fs::remove_dir_all(&dir);
        let (p, d) = (pack_file.clone(), dir.clone());
        let read = tokio::task::spawn_blocking(move || pack::read(&p, &d)).await?;
        let mut m = match read {
            Ok(m) => m,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                let _ = std::fs::remove_file(&pack_file);
                return Err(e.context("reading the pack"));
            }
        };
        if m.move_id != id || m.session_id != sid {
            bail!("the pack is another move's");
        }
        if !cmd.name.trim().is_empty() {
            m.name = cmd.name.clone();
        }
        if cmd.model.is_some() {
            m.model = cmd.model.clone();
        }
        write_json(&mpath, &m)?;
        let _ = std::fs::remove_file(&pack_file);
        m
    };
    let code = manifest
        .code
        .clone()
        .context("the pack has no git checkout")?;

    let repo = find_repo(ctx, rec, cmd, code.github.as_deref()).await?;
    let root = repo.join(".claude").join("worktrees");
    if let (Some(h), Some(a), false) = (rec.home.clone(), rec.home_applied.clone(), rec.applied) {
        // A return home cut off (an agent restart): undone, then tried again.
        let (t, b, ap) = (h.top.clone(), h.branch.clone(), a);
        let why =
            tokio::task::spawn_blocking(move || git::undo_home(&t, b.as_deref(), &ap)).await?;
        if let Some(why) = why {
            tracing::warn!(move_id = %id, "undoing a cut-off return home: {why}");
        }
        drop_incoming(&h.top, &id);
        (rec.home, rec.home_applied) = (None, None);
        ctx.save(rec)?;
    }
    let home_wt = if rec.workdir.is_none() {
        go_home(ctx, prof, rec, &repo, &dir, &code).await?
    } else {
        None
    };
    let wt = match home_wt.or_else(|| rec.workdir.clone().filter(|w| rec.applied && w.is_dir())) {
        Some(w) => w,
        None => {
            rec.step = MoveStep::Unpacking;
            rec.detail = Some("fetching from the remote".into());
            ctx.save(rec)?;
            if let Some(half) = rec.workdir.clone() {
                // Cut off while it was made (an agent restart): made again from scratch.
                let (r, b) = (repo.clone(), rec.branches_before.clone());
                tokio::task::spawn_blocking(move || undo_half_made(&r, &half, &b)).await?;
            }
            if let Err(e) = clone::fetch(&repo).await {
                // The bundle may hold everything; `apply` says when it doesn't.
                tracing::info!(move_id = %id, "fetching before a move's unpack: {e:#}");
            }
            let name = match rec.workdir.as_deref().and_then(Path::file_name) {
                Some(n) => n.to_string_lossy().into_owned(),
                None => pick_name(&root, &sid)?,
            };
            let before = match rec.workdir {
                Some(_) if !rec.branches_before.is_empty() => {
                    rec.branches_before.iter().cloned().collect()
                }
                _ => branches(&repo),
            };
            rec.workdir = Some(root.join(&name));
            rec.branches_before = before.iter().cloned().collect();
            rec.applied = false;
            rec.detail = None;
            ctx.save(rec)?;
            // The session's branch as the repo has it: one the move fast-forwards is moved back
            // by an abort.
            let tip_before = code.branch.as_deref().and_then(|b| {
                git_out(
                    &repo,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("refs/heads/{b}"),
                    ],
                )
                .ok()
            });
            let (r, b, c, ro) = (
                repo.clone(),
                dir.join("code.bundle"),
                code.clone(),
                root.clone(),
            );
            let wt =
                tokio::task::spawn_blocking(move || git::apply(&r, &b, &c, &ro, &name)).await??;
            let branch = git_out(&wt, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
            rec.created_branch = branch.as_ref().is_some_and(|b| !before.contains(b));
            let fast_forwarded = !rec.created_branch
                && branch.is_some()
                && branch.as_deref() == code.branch.as_deref()
                && tip_before.as_deref().is_some_and(|t| t != code.head);
            (rec.ff_from, rec.ff_to) = if fast_forwarded {
                (tip_before, Some(code.head.clone()))
            } else {
                (None, None)
            };
            rec.ref_name = branch;
            rec.workdir = Some(wt.clone());
            rec.applied = true;
            rec.branches_before = Vec::new();
            ctx.save(rec)?;
            wt
        }
    };

    // Back home, an ignored file the session took along and nobody changed since is replaced
    // by the session's newer copy.
    let replace: Option<(Vec<PathBuf>, std::time::SystemTime)> = rec.home.as_ref().and_then(|_| {
        home::get(&ctx.state_dir, &sid, rec.profile.as_deref())
            .and_then(|h| h.picked_at.map(|at| (h.carried, at)))
    });
    let (src, to) = (dir.join("ignored"), wt.clone());
    tokio::task::spawn_blocking(move || copy_ignored(&src, &to, replace.as_ref())).await??;
    let new_cwd = folder_in(&wt, &code.rel_cwd);
    std::fs::create_dir_all(&new_cwd).context("making the session's folder")?;
    let (cfg, s, nc, d) = (prof.dir.clone(), sid.clone(), new_cwd.clone(), dir.clone());
    let installed =
        tokio::task::spawn_blocking(move || conversation::install(&cfg, &s, &nc, &d)).await??;
    rec.installed = installed;
    ctx.save(rec)?;
    if !manifest.durable_crons.is_empty() {
        // At the session's folder, or at the checkout's top where the source had them there.
        let at_top = &manifest.extra.durable_top_ids;
        let (top, here): (Vec<_>, Vec<_>) = manifest
            .durable_crons
            .iter()
            .cloned()
            .partition(|t| at_top.contains(&t.id));
        for (place, tasks) in [(&new_cwd, here), (&wt, top)] {
            if !tasks.is_empty() {
                crons::write_into(place, &tasks, place)
                    .context("writing the session's durable schedules")?;
            }
        }
    }
    let file = trust::claude_json(&prof.dir, &ctx.home);
    trust::grant(&file, &ctx.state_dir, &prof.id, std::slice::from_ref(&wt))
        .context("trusting the new folder")?;

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&pack_file);
    let _ = std::fs::remove_file(ctx.file(&id, "unpack.json"));
    rec.step = MoveStep::Prepared;
    rec.detail = None;
    ctx.save(rec)
}

/// Return the session to the checkout it left on this machine, when that is still as it was
/// left ([`home::HomeRecord`], [`git::home_misfit`]) and no other session runs in it: the
/// checkout, else `None` (the session gets a new worktree; nothing changed).
async fn go_home(
    ctx: &MoveCtx,
    prof: &MoveProfile,
    rec: &mut AgentMove,
    repo: &Path,
    dir: &Path,
    code: &git::CodeState,
) -> Result<Option<PathBuf>> {
    let sid = rec.session_id.clone();
    let Some(h) = home::get(&ctx.state_dir, &sid, rec.profile.as_deref()) else {
        return Ok(None);
    };
    let top = h.home.top.clone();
    let canon = top.canonicalize().unwrap_or_else(|_| top.clone());
    // Not knowing counts as busy.
    let busy_there = match prof.cli.list_without_prs().await {
        Ok(rows) => rows
            .iter()
            .find(|r| {
                r.session_id != sid && r.pid.is_some() && in_checkout(Path::new(&r.cwd), &canon)
            })
            .map(|r| format!("session {} runs there", r.session_id)),
        Err(e) => Some(format!("the sessions here could not be listed ({e:#})")),
    };
    if let Some(why) = busy_there {
        tracing::info!(move_id = %rec.id, "not back to its old checkout: {why}");
        return Ok(None);
    }
    let (r, hm, c, s) = (
        repo.to_path_buf(),
        h.home.clone(),
        code.clone(),
        sid.clone(),
    );
    let misfit = tokio::task::spawn_blocking(move || git::home_misfit(&r, &hm, &c, &s)).await?;
    match misfit {
        Ok(None) => {}
        Ok(Some(why)) => {
            tracing::info!(move_id = %rec.id, "not back to its old checkout: {why}");
            return Ok(None);
        }
        Err(e) => {
            tracing::info!(move_id = %rec.id, "not back to its old checkout: {e:#}");
            return Ok(None);
        }
    }
    rec.step = MoveStep::Unpacking;
    rec.detail = Some("back to its old checkout".into());
    // Kept before anything there changes: an abort or a restart meanwhile undoes it.
    rec.home = Some(h.home.clone());
    rec.home_applied = Some(git::planned_home(code, &h.home));
    rec.applied = false;
    ctx.save(rec)?;
    let (r, b, c, hm, name) = (
        repo.to_path_buf(),
        dir.join("code.bundle"),
        code.clone(),
        h.home.clone(),
        rec.id.clone(),
    );
    let (moves, mid) = (ctx.moves.clone(), rec.id.clone());
    let go_on = move || {
        moves
            .get(&mid)
            .is_some_and(|r| !matches!(r.step, MoveStep::Aborting | MoveStep::Aborted))
    };
    let applied =
        tokio::task::spawn_blocking(move || git::apply_home(&r, &b, &c, &hm, &name, &go_on))
            .await?;
    match applied {
        Ok(Some(a)) => {
            rec.ref_name = h.home.branch.clone();
            rec.created_branch = false;
            (rec.ff_from, rec.ff_to) = (None, None);
            rec.home_applied = Some(a);
            rec.workdir = Some(top.clone());
            rec.applied = true;
            rec.detail = None;
            ctx.save(rec)?;
            Ok(Some(top))
        }
        Ok(None) => {
            drop_incoming(repo, &rec.id);
            (rec.home, rec.home_applied) = (None, None);
            ctx.save(rec)?;
            tracing::info!(move_id = %rec.id, "not back to its old checkout: its branch went another way, or a file it adds is there already");
            Ok(None)
        }
        Err(e) => {
            drop_incoming(repo, &rec.id);
            (rec.home, rec.home_applied) = (None, None);
            ctx.save(rec)?;
            tracing::info!(move_id = %rec.id, "not back to its old checkout: {e:#}");
            Ok(None)
        }
    }
}

/// Whether the folder `cwd` is in the checkout whose (canonical) top is `top`: inside it, and not
/// in another checkout nested there (one of its worktrees under `.claude/worktrees/`, say).
fn in_checkout(cwd: &Path, top: &Path) -> bool {
    let Ok(cwd) = cwd.canonicalize() else {
        return false;
    };
    cwd.starts_with(top)
        && !cwd
            .ancestors()
            .take_while(|a| *a != top)
            .any(|a| std::fs::symlink_metadata(a.join(".git")).is_ok())
}

/// The session's folder in the worktree `wt` (`wt` itself, without a trailing `/`, for the top:
/// Claude Code files the conversation under the folder's exact path).
fn folder_in(wt: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        wt.to_path_buf()
    } else {
        wt.join(rel)
    }
}

/// The repo the session's code goes in: the one the command names, else a clone of its GitHub
/// project (the command's, else the pack's).
async fn find_repo(
    ctx: &MoveCtx,
    rec: &mut AgentMove,
    cmd: &UnpackCmd,
    github: Option<&str>,
) -> Result<PathBuf> {
    let repos = (ctx.repos)();
    if let Some(dir) = cmd.repo.as_ref().and_then(|r| repos.get(r)) {
        if Path::new(dir).is_dir() {
            return Ok(PathBuf::from(dir));
        }
    }
    let project = cmd
        .clone
        .as_deref()
        .or(github)
        .filter(|p| valid_github_project(p))
        .with_context(|| {
            format!(
                "{} has no copy of the session's repo{}, and it can't be cloned",
                ctx.machine,
                cmd.repo
                    .as_deref()
                    .map(|r| format!(" {r}"))
                    .unwrap_or_default()
            )
        })?
        .to_owned();
    rec.step = MoveStep::Cloning;
    rec.detail = Some(format!("cloning {project}"));
    ctx.save(rec)?;
    // A clone says no percent: its time so far, now and then.
    let started = std::time::Instant::now();
    let cloning = clone::clone(&ctx.clone_root, &project);
    tokio::pin!(cloning);
    let mut tick =
        tokio::time::interval_at(tokio::time::Instant::now() + CLONE_REFRESH, CLONE_REFRESH);
    let dir = loop {
        tokio::select! {
            done = &mut cloning => break done?,
            _ = tick.tick() => {
                rec.detail = Some(format!("cloning {project} ({})", elapsed(started.elapsed())));
                ctx.save(rec)?;
            }
        }
    };
    clone::remember(&ctx.state_dir, &dir)?;
    Ok(dir)
}

/// `40s`, `2m`, `1h 5m`.
fn elapsed(d: std::time::Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

/// The new worktree's name: `moved-<first 8 of the session id>`, then `-2`, `-3`… while taken.
fn pick_name(root: &Path, session_id: &str) -> Result<String> {
    let base = format!("moved-{}", job_of(session_id)?);
    if std::fs::symlink_metadata(root.join(&base)).is_err() {
        return Ok(base);
    }
    for n in 2..1000 {
        let name = format!("{base}-{n}");
        if std::fs::symlink_metadata(root.join(&name)).is_err() {
            return Ok(name);
        }
    }
    bail!("too many moved copies of the session in this repo")
}

/// The repo's local branches.
fn branches(repo: &Path) -> BTreeSet<String> {
    git_out(
        repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
    )
    .map(|o| o.lines().map(str::to_owned).collect())
    .unwrap_or_default()
}

/// Put the carried ignored files (unpacked under `src`) in the worktree `wt` at their paths
/// with the mode they were unpacked with, leaving any file already there alone, except one of
/// `replace`'s files (relative paths) not modified after its time.
fn copy_ignored(
    src: &Path,
    wt: &Path,
    replace: Option<&(Vec<PathBuf>, std::time::SystemTime)>,
) -> Result<()> {
    fn walk(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(root.join(rel)) else {
            return;
        };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            let r = rel.join(e.file_name());
            if t.is_dir() {
                walk(root, &r, out);
            } else if t.is_file() {
                out.push(r);
            }
        }
    }
    let mut files = Vec::new();
    walk(src, Path::new(""), &mut files);
    for rel in files {
        if !clean_rel(&rel) || rel.components().any(|c| c.as_os_str() == ".git") {
            bail!("an ignored file has a bad path");
        }
        let to = wt.join(&rel);
        if let Ok(meta) = std::fs::symlink_metadata(&to) {
            let unchanged_since_left = replace.is_some_and(|(files, at)| {
                meta.is_file() && files.contains(&rel) && meta.modified().is_ok_and(|m| m <= *at)
            });
            if !unchanged_since_left {
                continue;
            }
        }
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent).context("making an ignored file's folder")?;
        }
        let from = src.join(&rel);
        let bytes = std::fs::read(&from).context("reading an unpacked file")?;
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(&from).map_or(0o600, |m| m.permissions().mode())
        };
        crate::fsutil::atomic_write(&to, &bytes, super::pack::carried_mode(mode))
            .context("writing an ignored file")?;
    }
    Ok(())
}

/// Remove the worktree `wt` of `repo` (by git, else its folder and git's note of it).
fn remove_worktree(repo: &Path, wt: &Path) {
    // A main checkout (its `.git` a folder, not a linked worktree's file) is never removed.
    if wt.join(".git").is_dir() {
        tracing::warn!("a move would have removed a main checkout; left it");
        return;
    }
    if std::fs::symlink_metadata(wt).is_err() {
        let _ = git_out(repo, &["worktree", "prune"]);
        return;
    }
    let w = wt.to_string_lossy().into_owned();
    if git_out(repo, &["worktree", "remove", "--force", &w]).is_err() {
        let _ = std::fs::remove_dir_all(wt);
        let _ = git_out(repo, &["worktree", "prune"]);
    }
}

/// Drop the bundle's refs a worktree named `name` was made from.
fn drop_incoming(repo: &Path, name: &str) {
    let prefix = format!("refs/pooltime/incoming/{name}/");
    if let Ok(refs) = git_out(repo, &["for-each-ref", "--format=%(refname)", &prefix]) {
        for r in refs.lines() {
            let _ = git_out(repo, &["update-ref", "-d", r]);
        }
    }
}

/// Undo a worktree `wt` of `repo` that an agent restart cut off while it was made: the
/// worktree, a branch it made (one not in `before`, the repo's branches before it) and the
/// bundle's refs.
fn undo_half_made(repo: &Path, wt: &Path, before: &[String]) {
    // Only the worktree's own: without its `.git` git would read the checkout above it.
    let branch = std::fs::symlink_metadata(wt.join(".git"))
        .is_ok()
        .then(|| git_out(wt, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok())
        .flatten();
    remove_worktree(repo, wt);
    if let Some(b) = branch.filter(|b| !before.is_empty() && !before.contains(b)) {
        let _ = git_out(repo, &["update-ref", "-d", &format!("refs/heads/{b}")]);
    }
    if let Some(name) = wt.file_name() {
        drop_incoming(repo, &name.to_string_lossy());
    }
}

/// Undo what unpacking made here: the worktree (and its branch, when the move made it), the
/// bundle's refs, the conversation files written, and the move's files.
fn undo(ctx: &MoveCtx, rec: &mut AgentMove) {
    if let (Some(h), Some(a)) = (rec.home.take(), rec.home_applied.take()) {
        // Back home: the checkout goes back as it was left (its replaced ignored files keep the
        // session's newer copies).
        if let Some(why) = super::git::undo_home(&h.top, h.branch.as_deref(), &a) {
            tracing::warn!(move_id = %rec.id, "undoing a return home: {why}");
        }
        drop_incoming(&h.top, &rec.id);
        rec.workdir = None;
        rec.applied = false;
    } else if let Some(wt) = rec.workdir.clone() {
        // `<repo>/.claude/worktrees/<name>`.
        let repo = wt.ancestors().nth(3).map(Path::to_path_buf);
        let name = wt.file_name().map(|n| n.to_string_lossy().into_owned());
        if let (Some(repo), Some(name)) = (repo, name) {
            if !rec.applied {
                // Cut off while it was made: its branch, if it made one, is not known yet.
                let before = std::mem::take(&mut rec.branches_before);
                undo_half_made(&repo, &wt, &before);
            } else {
                if wt.exists() {
                    remove_worktree(&repo, &wt);
                }
                if let (true, Some(b)) = (rec.created_branch, rec.ref_name.as_deref()) {
                    let _ = git_out(&repo, &["update-ref", "-d", &format!("refs/heads/{b}")]);
                }
                // A branch the move fast-forwarded goes back, unless it moved on since.
                if let (Some(b), Some(from), Some(to)) = (
                    rec.ref_name.as_deref(),
                    rec.ff_from.take(),
                    rec.ff_to.take(),
                ) {
                    let _ = git_out(
                        &repo,
                        &["update-ref", &format!("refs/heads/{b}"), &from, &to],
                    );
                }
                drop_incoming(&repo, &name);
            }
        }
        rec.created_branch = false;
        rec.applied = false;
    }
    if let Ok(p) = ctx.profile(rec.profile.as_deref()) {
        for f in rec.installed.drain(..) {
            if clean_rel(&f) {
                let _ = std::fs::remove_file(p.dir.join(f));
            }
        }
    }
    let _ = std::fs::remove_dir_all(ctx.file(&rec.id, "d"));
    for ext in ["pack", "part", "manifest.json", "unpack.json"] {
        let _ = std::fs::remove_file(ctx.file(&rec.id, ext));
    }
}

/// After an agent restart: carry on unpacking with the command kept beside the record, else
/// (none kept) undo and fail, so the server aborts the move and the source runs it again.
pub fn cut_off(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    if let Ok(cmd) = read_json::<UnpackCmd>(&ctx.file(id, "unpack.json")) {
        if cmd.move_id == id {
            carry_on(ctx, cmd);
            return Ok(());
        }
    }
    let mut rec = ctx.moves.get(id).context("this machine has no such move")?;
    undo(ctx, &mut rec);
    rec.step = MoveStep::Failed;
    rec.error = Some(format!(
        "the agent on {} restarted while unpacking",
        ctx.machine
    ));
    ctx.save(&mut rec)
}

/// `MoveGo`: the server committed the move; start the session here in the background (again
/// after a failed start, never twice). Running already: reported again.
pub fn go(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    let rec = ctx.moves.get(id).context("this machine has no such move")?;
    if rec.side != MoveSide::Target {
        bail!("this machine is not the move's target");
    }
    let retry = rec.step == MoveStep::Failed && ctx.file(id, "manifest.json").is_file();
    match rec.step {
        MoveStep::Running => {
            ctx.report_again();
            Ok(())
        }
        MoveStep::Prepared | MoveStep::Committed | MoveStep::Resuming => {
            let (c, i) = (ctx.clone(), id.to_owned());
            ctx.spawn(id, async move { go_drive(&c, &i).await });
            Ok(())
        }
        _ if retry => {
            let (c, i) = (ctx.clone(), id.to_owned());
            ctx.spawn(id, async move { go_drive(&c, &i).await });
            Ok(())
        }
        _ => {
            ctx.report_again();
            bail!("the session is not ready here")
        }
    }
}

async fn go_drive(ctx: &MoveCtx, id: &str) {
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    let res = match ctx.profile(rec.profile.as_deref()) {
        Ok(p) => {
            let p = p.clone();
            go_steps(ctx, &p, &mut rec).await
        }
        Err(e) => Err(e),
    };
    if let Err(e) = res {
        tracing::warn!(move_id = %id, error = %format!("{e:#}"), "a moved session did not start");
        rec.step = MoveStep::Failed;
        rec.detail = None;
        rec.error = Some(format!(
            "starting the session on {} failed: {e:#}",
            ctx.machine
        ));
        if let Err(e) = ctx.save(&mut rec) {
            tracing::warn!(move_id = %id, "{e:#}");
        }
    }
}

async fn go_steps(ctx: &MoveCtx, prof: &MoveProfile, rec: &mut AgentMove) -> Result<()> {
    let manifest: Manifest = read_json(&ctx.file(&rec.id, "manifest.json"))?;
    let code = manifest
        .code
        .clone()
        .context("the pack has no git checkout")?;
    let sid = rec.session_id.clone();
    let job = job_of(&sid)?;
    rec.step = MoveStep::Resuming;
    rec.error = None;
    ctx.save(rec)?;
    if !rec.started_job {
        let wt = rec
            .workdir
            .clone()
            .filter(|w| w.is_dir())
            .context("the session's new folder is gone")?;
        let new_cwd = folder_in(&wt, &code.rel_cwd);
        let started_here = |attempted| started_in(&prof.dir, &job, &new_cwd, &wt, attempted);
        match started_here(rec.resume_attempted) {
            // A resume that ran before (the agent restarted after it, or it failed after
            // starting the job): it is running here; never removed, never started twice.
            Some(true) => {}
            // A job record for the id from elsewhere (an earlier move away from here) would
            // make the resume start a copy: remove it first (its transcript stays).
            Some(false) => prof
                .cli
                .remove(&job)
                .await
                .context("removing an old job record of the session")?,
            None => {}
        }
        if started_here(rec.resume_attempted) != Some(true) {
            if let Some(peers) = &ctx.peers {
                // A stand-in for the session (the source's export may still list it for a
                // while) would make Claude Code see it live and start a copy.
                peers
                    .release_session(&sid, STANDIN_HOLD, STANDIN_WAIT)
                    .await;
            }
            // Kept before the resume: from now on its outcome is unknown until the job is read.
            rec.resume_attempted = true;
            ctx.save(rec)?;
            let note = resume_note(&ctx.machine, &manifest, rec, &new_cwd);
            let resumed = prof
                .cli
                .resume_bg(
                    &new_cwd,
                    &sid,
                    &manifest.name,
                    manifest.model.as_deref(),
                    manifest.effort.as_deref(),
                    &note,
                )
                .await;
            if let Err(e) = resumed {
                if started_here(rec.resume_attempted) != Some(true) {
                    return Err(e);
                }
                tracing::warn!(move_id = %rec.id, "the resume said {e:#}, but the session started");
            }
        }
        // Kept before it is reported: from now on the move can't be undone here.
        rec.started_job = true;
        ctx.save(rec)?;
        if rec.home.is_some() {
            // Back home: the record of how it left is used up.
            home::forget(&ctx.state_dir, &rec.session_id);
            drop_incoming(&wt, &rec.id);
        } else if let (Some(repo), Some(name)) = (wt.ancestors().nth(3), wt.file_name()) {
            // `<repo>/.claude/worktrees/<name>`: its bundle's refs are no longer needed.
            drop_incoming(repo, &name.to_string_lossy());
        }
    }
    rec.detail = verify_schedules(ctx, prof, &manifest, &job).await;
    rec.step = MoveStep::Running;
    ctx.save(rec)?;
    let (cfg, j, extra) = (prof.dir.clone(), job.clone(), manifest.extra.clone());
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || keep_looks(&cfg, &j, &extra)).await {
        tracing::warn!(move_id = %rec.id, "keeping a moved session's pin, colour or order: {e:#}");
    }
    let _ = std::fs::remove_file(ctx.file(&rec.id, "manifest.json"));
    Ok(())
}

/// Give the job `job` here the pin, colour and place in its group the session had on the
/// source (a colour it has already is kept).
fn keep_looks(cfg: &Path, job: &str, extra: &pack::Extra) -> Result<()> {
    use crate::fleet::claude::{jobfiles, pins};
    let mut errors = Vec::new();
    if extra.pinned {
        if let Err(e) = pins::set(cfg, job, true) {
            errors.push(format!("pin: {e:#}"));
        }
    }
    if let Some(c) = extra.color.as_deref() {
        if let Err(e) = jobfiles::set_color_if_unset(cfg, job, c) {
            errors.push(format!("colour: {e:#}"));
        }
    }
    if let Some(o) = extra.order {
        if let Err(e) = jobfiles::set_order(cfg, job, o) {
            errors.push(format!("order: {e:#}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("{}", errors.join("; "))
    }
}

/// Whether the profile at `cfg` has a job record `job`: `Some(true)` when it runs in
/// `folder` (the moved session, started here), `Some(false)` when it is another folder's.
/// After a resume was tried here (`attempted`), a record that doesn't say its folder yet (no
/// `state.json`, or no `cwd` in it) is the resume's: never taken for a stale one. Nor is one
/// whose folder is elsewhere in the session's new worktree `wt` (the owner may have started it
/// by hand there): only a record from outside it is stale.
fn started_in(cfg: &Path, job: &str, folder: &Path, wt: &Path, attempted: bool) -> Option<bool> {
    let path = crate::fleet::claude::jobfiles::job_path(cfg, job)?;
    if !path.is_dir() {
        return None;
    }
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    match crate::fleet::claude::state::read(cfg, job).and_then(|s| s.cwd) {
        Some(c) => {
            let c = canon(Path::new(&c));
            Some(c == canon(folder) || c.starts_with(canon(wt)))
        }
        None => Some(attempted),
    }
}

/// When the session had live session-only crons: wait for them to be armed again
/// (`session_cron` in its job's `inFlight`); missing, ask it once to make them again, then
/// flag it.
async fn verify_schedules(
    ctx: &MoveCtx,
    prof: &MoveProfile,
    manifest: &Manifest,
    job: &str,
) -> Option<String> {
    // Waited for and flagged: only the ones the transcript re-arms. The cancelled ones are
    // asked for in the note, and listed again here once it is asked anyway.
    if manifest.session_crons.is_empty() || armed(ctx, prof, job).await {
        return None;
    }
    let list: Vec<String> = manifest
        .session_crons
        .iter()
        .chain(manifest.extra.cancelled_crons.iter().filter(|c| !c.durable))
        .map(|c| {
            format!(
                "cron `{}`, {}, prompt: {}",
                c.cron,
                if c.recurring { "recurring" } else { "once" },
                c.prompt
            )
        })
        .collect();
    let text = format!(
        "[pooltime] Your schedules did not come back after the move. Check CronList first; \
         create only the missing ones, exactly, with CronCreate: {}",
        list.join("; ")
    );
    if let Err(e) = prof.cli.reply_session(&manifest.session_id, &text).await {
        tracing::warn!(move_id = %manifest.move_id, "asking a moved session for its schedules: {e:#}");
    }
    if armed(ctx, prof, job).await {
        None
    } else {
        Some(NOT_RESTORED.into())
    }
}

/// Whether the job's `state.json` shows a session cron, within the verify wait.
async fn armed(ctx: &MoveCtx, prof: &MoveProfile, job: &str) -> bool {
    let deadline = tokio::time::Instant::now() + ctx.timing.verify;
    loop {
        let has = crate::fleet::claude::state::read(&prof.dir, job)
            .and_then(|s| s.in_flight)
            .is_some_and(|f| f.kinds.iter().any(|k| k == "session_cron"));
        if has {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(ctx.timing.verify_poll).await;
    }
}

/// `n KiB` / `n MiB`.
fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

/// The first message of the moved session, now on `machine`.
fn resume_note(machine: &str, m: &Manifest, rec: &AgentMove, new_cwd: &Path) -> String {
    let mut s = if new_cwd == m.old_cwd {
        format!(
            "[pooltime] This session moved from {} to {}. Your folder is `{}`, the same path as on {}.",
            m.from_machine,
            machine,
            new_cwd.display(),
            m.from_machine
        )
    } else {
        format!(
            "[pooltime] This session moved from {} to {}. Your folder is now `{}` (was `{}`).",
            m.from_machine,
            machine,
            new_cwd.display(),
            m.old_cwd.display()
        )
    };
    let was = m.code.as_ref().and_then(|c| c.branch.as_deref());
    match rec.ref_name.as_deref() {
        Some(b) if rec.home.is_some() => {
            s.push_str(&format!(
                " That is the folder you left on this machine, unchanged since: you are back on \
                 branch `{b}`, at your latest commit; all changes are unstaged."
            ));
        }
        Some(b) => {
            s.push_str(&format!(" Branch `{b}`"));
            if let Some(was) = was.filter(|w| *w != b) {
                s.push_str(&format!(
                    " (a new branch tracking the same upstream: `{was}` is checked out \
                     elsewhere on this machine)"
                ));
            }
            s.push_str("; all changes are unstaged.");
        }
        None => s.push_str(" Detached HEAD; all changes are unstaged."),
    }
    if m.extra.stashes > 0 {
        s.push_str(&format!(
            " {} git stash entr{} stayed on {} (they did not move).",
            m.extra.stashes,
            if m.extra.stashes == 1 { "y" } else { "ies" },
            m.from_machine
        ));
    }
    if let Some(c) = m.code.as_ref().filter(|c| !c.other_unpushed.is_empty()) {
        const SHOWN: usize = 10;
        let mut list = c
            .other_unpushed
            .iter()
            .take(SHOWN)
            .map(|b| format!("`{b}`"))
            .collect::<Vec<_>>()
            .join(", ");
        if c.other_unpushed.len() > SHOWN {
            list.push_str(&format!(" and {} more", c.other_unpushed.len() - SHOWN));
        }
        s.push_str(&format!(
            " Other local branches with unpushed commits stayed on {}: {list}.",
            m.from_machine
        ));
    }
    let mut schedules: Vec<String> = m
        .session_crons
        .iter()
        .map(|c| format!("`{}` {}", c.cron, c.prompt))
        .collect();
    schedules.extend(m.durable_crons.iter().map(|t| {
        let field = |k: &str| t.rest.get(k).and_then(|v| v.as_str()).unwrap_or("");
        format!("`{}` {} (durable)", field("cron"), field("prompt"))
    }));
    if !schedules.is_empty() {
        s.push_str(&format!(
            " Your schedules should re-arm: {}. Check CronList and re-create only what is \
             missing.",
            schedules.join("; ")
        ));
    }
    if !m.extra.cancelled_crons.is_empty() {
        let list: Vec<String> = m
            .extra
            .cancelled_crons
            .iter()
            .map(|c| {
                format!(
                    "`{}` {}{}",
                    c.cron,
                    c.prompt,
                    if c.durable { " (durable)" } else { "" }
                )
            })
            .collect();
        s.push_str(&format!(
            " You cancelled these schedules while winding down; re-create them with \
             CronCreate: {}.",
            list.join("; ")
        ));
    }
    if m.extra.wakeup_pending {
        s.push_str(
            " You had a self-paced loop wake-up pending; it did not move. Schedule it again \
             (ScheduleWakeup) if you still need it.",
        );
    }
    if !m.in_flight.is_empty() {
        let list: Vec<String> = m
            .in_flight
            .iter()
            .map(|c| format!("{}: `{}`", c.kind, c.what))
            .collect();
        s.push_str(&format!(
            " These were running before the move and are not now: {}.",
            list.join("; ")
        ));
    }
    if let Some(h) = m.handover.as_deref().filter(|h| !h.trim().is_empty()) {
        s.push_str(&format!(" Your handover was: {h}"));
        if !h.ends_with(['.', '!', '?']) {
            s.push('.');
        }
    }
    if !m.skipped.is_empty() {
        let shown: Vec<String> = m
            .skipped
            .iter()
            .take(5)
            .map(|k| format!("`{}` ({}, {})", k.path, size(k.bytes), k.why))
            .collect();
        let more = m.skipped.len().saturating_sub(shown.len());
        s.push_str(&format!(
            " Ignored files left behind on {}: {}{}.",
            m.from_machine,
            shown.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        ));
    }
    s.push_str(" Start again what you still need, and rebuild anything that needs build output.");
    s
}

/// `MoveAbort` on the target: undo the unpack. Refused once the session started here (it owns
/// the session now); the refusal is reported.
pub fn abort(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    let mut rec = ctx.moves.get(id).context("this machine has no such move")?;
    // Started, or maybe starting: the session may run here, so it is not undone.
    let starting = rec.step == MoveStep::Resuming
        || rec.resume_attempted
        || (ctx.driving(id) && !unpacking(rec.step) && rec.step != MoveStep::Aborting);
    if rec.started_job || starting {
        let why = format!(
            "the session already started (or is starting) on {}; the move can't be undone there",
            ctx.machine
        );
        rec.error = Some(why.clone());
        ctx.save(&mut rec)?;
        bail!("{why}");
    }
    if rec.step == MoveStep::Aborted {
        ctx.report_again();
        return Ok(());
    }
    let (c, i) = (ctx.clone(), id.to_owned());
    ctx.replace(id, async move { abort_drive(&c, &i).await });
    Ok(())
}

async fn abort_drive(ctx: &MoveCtx, id: &str) {
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    rec.step = MoveStep::Aborting;
    rec.detail = None;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
    undo(ctx, &mut rec);
    rec.workdir = None;
    rec.step = MoveStep::Aborted;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::activity::LiveCron;

    #[test]
    fn a_session_in_one_of_the_checkouts_worktrees_is_not_in_the_checkout() {
        let t = tempfile::tempdir().unwrap();
        let top = t.path().join("app");
        let wt = top.join(".claude/worktrees/feat-x");
        std::fs::create_dir_all(top.join(".git")).unwrap();
        std::fs::create_dir_all(wt.join("src")).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: ../../../.git/worktrees/feat-x\n").unwrap();
        std::fs::create_dir_all(top.join("docs")).unwrap();
        let canon = top.canonicalize().unwrap();
        assert!(in_checkout(&top, &canon));
        assert!(in_checkout(&top.join("docs"), &canon));
        assert!(!in_checkout(&wt, &canon));
        assert!(!in_checkout(&wt.join("src"), &canon));
        assert!(!in_checkout(t.path(), &canon));
        assert!(!in_checkout(&top.join("gone"), &canon));
    }

    fn manifest() -> Manifest {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "move_id": "m1",
            "session_id": "8e1b4946-9a00-4707-9744-fc42659b67c7",
            "name": "fix-login",
            "from_machine": "laptop",
            "old_cwd": "/Users/me/git/demo",
            "session_crons": [{"id": "8570e969", "cron": "*/5 * * * *", "prompt": "check CI"}],
            "durable_crons": [{"id": "c1", "cron": "0 9 * * *", "prompt": "standup",
                               "createdBySessionId": "8e1b4946-9a00-4707-9744-fc42659b67c7"}],
        }))
        .unwrap()
    }

    #[test]
    fn the_note_does_not_name_an_unchanged_path_twice() {
        let m = manifest();
        let rec = AgentMove::new("m1", &m.session_id, MoveSide::Target, "laptop");
        let note = resume_note("mini-1", &m, &rec, Path::new("/Users/me/git/demo"));
        assert!(
            note.starts_with("[pooltime] This session moved from laptop to mini-1. Your folder is `/Users/me/git/demo`, the same path as on laptop."),
            "{note}"
        );
        assert!(!note.contains("(was"), "{note}");
    }

    #[test]
    fn the_note_says_what_should_re_arm_and_what_did_not_move() {
        let rec = AgentMove::new("m1", "s", MoveSide::Target, "laptop");
        let mut m = manifest();
        let note = resume_note("mini-1", &m, &rec, Path::new("/Users/me/code/demo"));
        assert!(
            note.contains(
                "Your schedules should re-arm: `*/5 * * * *` check CI; `0 9 * * *` standup \
                 (durable). Check CronList and re-create only what is missing."
            ),
            "{note}"
        );
        assert!(!note.contains("running again"), "{note}");
        assert!(!note.contains("wake-up"), "{note}");
        assert!(!note.contains("stash"), "{note}");

        m.extra.cancelled_crons = vec![LiveCron {
            id: Some("feed0001".into()),
            cron: "*/2 * * * *".into(),
            prompt: "watch the deploy".into(),
            recurring: true,
            durable: false,
        }];
        m.extra.wakeup_pending = true;
        m.extra.stashes = 2;
        let note = resume_note("mini-1", &m, &rec, Path::new("/Users/me/code/demo"));
        assert!(
            note.contains(
                "You cancelled these schedules while winding down; re-create them with \
                 CronCreate: `*/2 * * * *` watch the deploy."
            ),
            "{note}"
        );
        assert!(
            note.contains(
                "You had a self-paced loop wake-up pending; it did not move. Schedule it again \
                 (ScheduleWakeup) if you still need it."
            ),
            "{note}"
        );
        assert!(
            note.contains("2 git stash entries stayed on laptop (they did not move)."),
            "{note}"
        );
    }
}
