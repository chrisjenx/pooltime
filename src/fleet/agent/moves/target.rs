//! The target's side of a move: download the pack, put the session's code in a new worktree of
//! the repo (cloned first when missing), its ignored files, conversation and durable crons
//! beside it, and trust the folder ([`unpack`]), without starting anything; once the server
//! committed the move, resume the session there and check its schedules came back ([`go`]);
//! or, before it started, undo all of it ([`abort`]).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::pack::Manifest;
use super::{clean_rel, conversation, crons, git, git_out, home, pack, restore, transfer};
use super::{AgentMove, MoveCtx, MoveProfile};
use crate::fleet::agent::{clone, trust};
use crate::fleet::proto::{valid_github_project, MoveSide, MoveStep, PackRef, SessionStatus};

/// How long no peers stand-in is made for a session resumed here (it is local by then).
pub(super) const STANDIN_HOLD: std::time::Duration = std::time::Duration::from_secs(120);
/// How long the resume waits for a stopped stand-in of the session to go.
pub(super) const STANDIN_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// What the note says when a session's schedules did not come back.
pub const NOT_RESTORED: &str = "schedule not restored";
/// What it says when the session never got its first message, with its handover.
pub const NOT_TOLD: &str = "the session did not get its first message: tell it to go on";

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
            rec.error = Some(super::server_note(&format!("{e:#}")));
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
        rec.error = Some(super::server_note(&format!(
            "{what} failed on {}: {e:#}",
            ctx.machine
        )));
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
        // Files the source sent with rsync, taken already by a try a restart cut off: back to
        // the inbox, to be taken again.
        let inbox = ctx.file(&id, super::inbox::EXT);
        super::inbox::put_back(&dir, &inbox);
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
        if let Some(sent) = m.extra.sent.clone() {
            // The files came with rsync over fleet SSH: the inbox, checked, is the unpack
            // folder.
            rec.detail = Some("taking the files sent over ssh".into());
            ctx.save(rec)?;
            let (i, d) = (inbox.clone(), dir.clone());
            let taken =
                tokio::task::spawn_blocking(move || super::inbox::take(&i, &d, &sent)).await?;
            if let Err(e) = taken {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(e.context("taking the files sent over ssh"));
            }
            rec.detail = None;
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
    // From a source that moves the whole work tree and sends the commits with git: an older one
    // packs the session the old way.
    let (Some(whole), Some(way)) = (manifest.extra.tree.clone(), manifest.extra.git) else {
        bail!("{}", super::source::newer_needed(&cmd.from));
    };
    // Nor from one that doesn't know which conversation the session runs: it may have packed an
    // old one, and the source runs the session again when this fails.
    if manifest.extra.conversation_id.is_none() {
        bail!("{}", super::source::newer_needed(&cmd.from));
    }
    // Home folders come only from an older source that asked this machine before its update. It
    // would rename them once the session runs here, and delete them later: its only copy.
    if manifest
        .extra
        .deps
        .as_ref()
        .is_some_and(|d| !d.folders.is_empty())
    {
        bail!(
            "{} was updated while this move was starting; move the session again",
            ctx.machine
        );
    }
    // What an earlier try (cut off by an agent restart) put back is undone first, so what is
    // here is as the move found it.
    undo_restore(ctx, rec);
    ctx.save(rec)?;

    let repo = find_repo(ctx, rec, cmd, code.github.as_deref()).await?;
    {
        // The commits come with git ([`super::gitssh`]): here before anything uses them.
        rec.step = MoveStep::Unpacking;
        rec.detail = Some("bringing the session's commits".into());
        rec.incoming_repo = Some(repo.clone());
        ctx.save(rec)?;
        let bundle = dir.join("code.bundle");
        let b = super::gitssh::Bring {
            repo: &repo,
            move_id: &id,
            code: &code,
            way,
            from: &cmd.from,
            ssh_dir: &ctx.file(&id, "gitssh"),
            bundle: &bundle,
        };
        let how = match super::gitssh::bring(&b, ctx.ship.as_deref()).await? {
            super::gitssh::Brought::Here(how) => how,
            super::gitssh::Brought::Ask => {
                // Not over ssh, not on the git remote: the source is asked to put them there
                // (through the server), the pack's bundle the last way.
                let answer = ctx.file(&id, GIT_ANSWER);
                rec.git_ask = true;
                rec.detail = Some(format!(
                    "asking {} to put the session's commits on the git remote",
                    cmd.from
                ));
                ctx.save(rec)?;
                let got = wait_answer(&answer, ctx.timing.git_answer_wait).await;
                rec.git_ask = false;
                rec.detail = Some("bringing the session's commits".into());
                ctx.save(rec)?;
                let how = super::gitssh::after_asking(&b, got.as_ref()).await;
                let _ = std::fs::remove_file(&answer);
                how?
            }
        };
        tracing::info!(move_id = %id, "the session's commits: {how}");
        rec.detail = None;
        ctx.save(rec)?;
    }
    let root = repo.join(".claude").join("worktrees");
    if let (Some(h), Some(a), false) = (rec.home.clone(), rec.home_applied.clone(), rec.applied) {
        // A return home cut off (an agent restart): undone, then tried again.
        if !undo_tree(ctx, &id) {
            bail!(
                "a file an earlier try overwrote could not be put back (its old copy is kept in \
                 this machine's pooltime agent folder)"
            );
        }
        let (t, b, ap) = (h.top.clone(), h.branch.clone(), a);
        let why =
            tokio::task::spawn_blocking(move || git::undo_home(&t, b.as_deref(), &ap)).await?;
        if let Some(why) = why {
            tracing::warn!(move_id = %id, "undoing a cut-off return home: {why}");
        }
        drop_incoming(&h.top, &id);
        (rec.home, rec.home_applied, rec.adopted) = (None, None, false);
        ctx.save(rec)?;
    }
    let home_wt = if rec.workdir.is_none() {
        rec.main_aside = None;
        match go_home(ctx, rec, &repo, &dir, &code).await? {
            Some(w) => Some(w),
            None => match adopt_main(ctx, rec, &repo, &dir, &code).await? {
                Main::In(w) => Some(w),
                Main::Aside(why) => {
                    rec.main_aside = Some(why);
                    None
                }
                Main::Other => None,
            },
        }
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
                let (r, b, mid) = (repo.clone(), rec.branches_before.clone(), id.clone());
                tokio::task::spawn_blocking(move || undo_half_made(&r, &half, &b, &mid)).await?;
            }
            if let Err(e) = clone::fetch(&repo).await {
                // The bundle may hold everything; `apply` says when it doesn't.
                tracing::info!(move_id = %id, "fetching before a move's unpack: {e:#}");
            }
            // The folder claimed (made, empty) before the record names it, so no other move can
            // pick it meanwhile, nor this move's undo remove another's. An earlier try's name
            // first; beside a main checkout on the session's line, named after the branch.
            let prior = rec
                .workdir
                .as_deref()
                .and_then(Path::file_name)
                .map(|n| (n.to_string_lossy().into_owned(), rec.new_branch.clone()));
            let aside = rec.main_aside.and(code.branch.clone());
            let keep = source_worktree_name(&manifest, &code);
            let (r, ro, s2) = (repo.clone(), root.clone(), sid.clone());
            let (name, new_branch) = tokio::task::spawn_blocking(move || {
                claim_folder(&r, &ro, prior, aside.as_deref(), &s2, keep.as_deref())
            })
            .await??;
            let before = match rec.workdir {
                Some(_) if !rec.branches_before.is_empty() => {
                    rec.branches_before.iter().cloned().collect()
                }
                _ => branches(&repo),
            };
            rec.workdir = Some(root.join(&name));
            rec.new_branch = new_branch.clone();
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
            let (r, b, c, ro, mid) = (
                repo.clone(),
                dir.join("code.bundle"),
                code.clone(),
                root.clone(),
                id.clone(),
            );
            let wt = tokio::task::spawn_blocking(move || {
                git::apply_with(&r, &b, &c, &ro, &name, &mid, new_branch.as_deref())
            })
            .await??;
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

    // The whole work tree, over what git put there: in a checkout that was here before (home,
    // the main checkout) what it overwrites is kept for an abort. An earlier try's copy (cut
    // off by a restart) is undone first.
    if !undo_tree(ctx, &id) {
        bail!(
            "a file an earlier try overwrote could not be put back (its old copy is kept in this \
             machine's pooltime agent folder)"
        );
    }
    rec.detail = Some("copying the session's files into the checkout".into());
    ctx.save(rec)?;
    let sent = {
        let (src, to, existing) = (dir.join("ignored"), wt.clone(), rec.home.is_some());
        let (journal, backup) = (ctx.file(&id, TREE_JOURNAL), ctx.file(&id, OVERWRITTEN));
        let t = whole.clone();
        tokio::task::spawn_blocking(move || {
            let keep = existing.then_some(super::tree::Keep {
                journal: &journal,
                backup: &backup,
            });
            super::tree::place(&src, &to, &t, keep.as_ref())
        })
        .await??
    };
    // git's part (tracked and untracked files) against the tree the source captured, the
    // ignored files by the sizes it sent.
    let expected = match &rec.home_applied {
        Some(a) => a.to.clone(),
        None => code.wip.clone().unwrap_or_else(|| code.head.clone()),
    };
    // Before anything else is written there, and before the session can start here: the
    // checkout must hold exactly what the source captured.
    rec.detail = Some("checking the checkout against the session's".into());
    ctx.save(rec)?;
    // The schedules files the move writes below (an earlier try may have written them).
    let mut own: Vec<PathBuf> = if manifest.durable_crons.is_empty() {
        Vec::new()
    } else {
        let sched = Path::new(".claude").join("scheduled_tasks.json");
        vec![code.rel_cwd.join(&sched), sched]
    };
    // Back home: the untracked secrets it left there (never in a commit) are its own.
    if let Some(a) = &rec.home_applied {
        own.extend(a.leave.iter().map(PathBuf::from));
    }
    let w = wt.clone();
    let found =
        tokio::task::spawn_blocking(move || super::verify::check(&w, &expected, &sent, &own))
            .await??;
    if !found.is_empty() {
        tracing::warn!(move_id = %id, differs = %found.detail(), "the moved checkout does not match the session's");
        return Err(super::verify::Mismatched(found).into());
    }
    // The keys of the checkout's env files (never copied with it) from Deploy: one it lacks
    // fails the move here, before the switch.
    let checkout_env = match Some(&whole).filter(|t| !t.env_files.is_empty()) {
        Some(t) => {
            rec.detail = Some("checking the checkout's env keys in Bitwarden".into());
            ctx.save(rec)?;
            let (w, envs, from, read) = (
                wt.clone(),
                t.env_files.clone(),
                cmd.from.clone(),
                ctx.deploy.clone(),
            );
            tokio::task::spawn_blocking(move || {
                restore::plan_checkout_env(&w, &envs, &from, &|| read())
            })
            .await??
        }
        None => restore::CheckoutEnv::default(),
    };
    rec.detail = None;
    let new_cwd = folder_in(&wt, &code.rel_cwd);
    std::fs::create_dir_all(&new_cwd).context("making the session's folder")?;
    let (cfg, s, nc, d) = (prof.dir.clone(), sid.clone(), new_cwd.clone(), dir.clone());
    // Kept in the record before it is done; one an earlier try planned is carried on with.
    if rec.aside.is_none() {
        let (cfg, s, d) = (cfg.clone(), sid.clone(), dir.clone());
        rec.aside =
            tokio::task::spawn_blocking(move || conversation::Aside::plan(&cfg, &s, &d)).await??;
        ctx.save(rec)?;
    }
    let (aside, held) = (rec.aside.clone(), ctx.installing.clone().lock_owned().await);
    let installed = tokio::task::spawn_blocking(move || {
        let _held = held;
        if let Some(a) = aside {
            a.apply(&cfg)?;
        }
        conversation::install(&cfg, &s, &nc, &d)
    })
    .await??;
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
    if !checkout_env.is_empty() {
        restore_env(ctx, rec, checkout_env).await?;
    }
    let file = trust::claude_json(&prof.dir, &ctx.home);
    trust::grant_for_start(file, &ctx.state_dir, &prof.id, wt.clone())
        .await
        .context("trusting the new folder")?;

    // Files sent over rsync for a move that then fell back to the pack were never taken:
    // they go too.
    let gone = [dir.clone(), ctx.file(&id, super::inbox::EXT)];
    tokio::task::spawn_blocking(move || gone.iter().for_each(|d| _ = std::fs::remove_dir_all(d)))
        .await?;
    let _ = std::fs::remove_file(&pack_file);
    let _ = std::fs::remove_file(ctx.file(&id, "unpack.json"));
    // A source's push for it is taken: its note and hooks go (the refs stay with the move's).
    super::gitssh::forget_push(&ctx.state_dir, &id, false);
    rec.step = MoveStep::Prepared;
    rec.detail = None;
    ctx.save(rec)
}

/// Undo what restoring the checkout's env keys did here ([`restore::Journal`]).
fn undo_restore(ctx: &MoveCtx, rec: &mut AgentMove) {
    // A replaced file that could not go back keeps its old copy (and the journal) for later.
    if restore::undo_journal(&ctx.file(&rec.id, JOURNAL), &rec.id) {
        let _ = std::fs::remove_dir_all(ctx.file(&rec.id, "replaced"));
    } else {
        tracing::warn!(move_id = %rec.id, "a file the move replaced could not be put back; its old copy is kept");
    }
    rec.restored = None;
}

/// The journal of what a restore changed, beside its record (the name older versions gave it,
/// so what one of them left half done is undone).
const JOURNAL: &str = "deps.journal";

/// Write the keys of the checkout's env files (planned with [`restore::plan_checkout_env`]), each
/// change journaled before it is made so an abort (which stops it between files and waits for it)
/// or a restart undoes it.
async fn restore_env(ctx: &MoveCtx, rec: &mut AgentMove, plan: restore::CheckoutEnv) -> Result<()> {
    rec.detail = Some("restoring the checkout's env keys".into());
    ctx.save(rec)?;
    let (backup, tag, journal) = (
        ctx.file(&rec.id, "replaced"),
        rec.id.clone(),
        ctx.file(&rec.id, JOURNAL),
    );
    // Taken with no wait before the blocking task starts: an abort that stops this driver
    // finds it, tells it to stop and waits for it.
    let (stop, held) = ctx.restore_begin(&rec.id);
    let (w, res) = tokio::task::spawn_blocking(move || {
        let _held = held;
        let mut w = restore::Written::default();
        let res = (|| -> Result<()> {
            let mut run = restore::Run {
                journal: &mut restore::Journal::open(&journal)?,
                cancel: &stop,
                written: &mut w,
                backup: &backup,
            };
            restore::write_checkout_env(plan, &tag, &mut run)
        })();
        (w, res)
    })
    .await?;
    ctx.restore_done(&rec.id);
    rec.restored = Some(w);
    rec.detail = None;
    ctx.save(rec)?;
    res.context("restoring the checkout's env keys")
}

/// Return the session to the checkout it left on this machine, when that is still as it was
/// left ([`home::HomeRecord`], [`git::home_misfit`]; another session may run in it): the
/// checkout, else `None` (the session gets a new worktree; nothing changed).
async fn go_home(
    ctx: &MoveCtx,
    rec: &mut AgentMove,
    repo: &Path,
    dir: &Path,
    code: &git::CodeState,
) -> Result<Option<PathBuf>> {
    let Some(h) = home::get(&ctx.state_dir, &rec.session_id, rec.profile.as_deref()) else {
        return Ok(None);
    };
    enter_checkout(ctx, rec, repo, dir, code, h.home, false).await
}

/// Where [`adopt_main`] put the session.
enum Main {
    /// In the repo's main checkout.
    In(PathBuf),
    /// Not there, though it is on the session's branch: the session gets a worktree of its own
    /// named after the branch, and is told why.
    Aside(git::MainAside),
    /// The main checkout is on another branch (or none): a worktree as for any move.
    Other,
}

/// Put the session in the repo's main checkout `repo` when that is on the session's branch (or
/// one with its upstream), clean, with nothing staged or in progress, and at or behind the
/// session's commit: the branch is fast-forwarded and the session's work put there unstaged,
/// as when it goes home. Ahead of the session's commit, gone another way, or busy, it is left
/// alone (never merged into): [`Main::Aside`].
async fn adopt_main(
    ctx: &MoveCtx,
    rec: &mut AgentMove,
    repo: &Path,
    dir: &Path,
    code: &git::CodeState,
) -> Result<Main> {
    if code.branch.is_none() {
        return Ok(Main::Other);
    }
    let r = repo.to_path_buf();
    let found = tokio::task::spawn_blocking(move || git::main_line(&r)).await?;
    let Some((branch, head, upstream)) = found else {
        return Ok(Main::Other);
    };
    if !git::same_line(
        code.branch.as_deref(),
        code.upstream.as_deref(),
        Some(&branch),
        upstream.as_deref(),
    ) {
        return Ok(Main::Other);
    }
    let as_is = git::Home {
        top: repo.to_path_buf(),
        branch: Some(branch),
        upstream,
        kept: head.clone(),
        head: head.clone(),
        index_tree: None,
        leave: Vec::new(),
    };
    if let Some(w) = enter_checkout(ctx, rec, repo, dir, code, as_is, true).await? {
        return Ok(Main::In(w));
    }
    let (r, c) = (repo.to_path_buf(), code.clone());
    let why = tokio::task::spawn_blocking(move || git::main_aside(&r, &head, &c)).await?;
    tracing::info!(move_id = %rec.id, "not into the main checkout ({why:?}): a worktree named after the branch");
    Ok(Main::Aside(why))
}

/// Take the session into the checkout `to` (its home, or with `adopted` the repo's main
/// checkout as it is now) when [`git::home_misfit`] finds nothing against it.
async fn enter_checkout(
    ctx: &MoveCtx,
    rec: &mut AgentMove,
    repo: &Path,
    dir: &Path,
    code: &git::CodeState,
    to: git::Home,
    adopted: bool,
) -> Result<Option<PathBuf>> {
    let what = if adopted {
        "not into the main checkout"
    } else {
        "not back to its old checkout"
    };
    let top = to.top.clone();
    // Another session running in the checkout doesn't keep it away: the checkout must be exactly
    // as recorded (below), so that one changed nothing, and its files update under it as with
    // a pull.
    let (r, hm, c, s) = (
        repo.to_path_buf(),
        to.clone(),
        code.clone(),
        rec.session_id.clone(),
    );
    let misfit = tokio::task::spawn_blocking(move || git::home_misfit(&r, &hm, &c, &s)).await?;
    match misfit {
        Ok(None) => {}
        Ok(Some(why)) => {
            tracing::info!(move_id = %rec.id, "{what}: {why}");
            return Ok(None);
        }
        Err(e) => {
            tracing::info!(move_id = %rec.id, "{what}: {e:#}");
            return Ok(None);
        }
    }
    rec.step = MoveStep::Unpacking;
    rec.detail = Some(
        if adopted {
            "into the main checkout"
        } else {
            "back to its old checkout"
        }
        .into(),
    );
    // The bundle fetched and what changes worked out, before anything in the checkout does.
    let (r, b, c, hm, name) = (
        repo.to_path_buf(),
        dir.join("code.bundle"),
        code.clone(),
        to.clone(),
        rec.id.clone(),
    );
    let planned =
        tokio::task::spawn_blocking(move || git::plan_home(&r, &b, &c, &hm, &name)).await?;
    let plan = match planned {
        Ok(Some(p)) => p,
        Ok(None) => {
            drop_incoming(repo, &rec.id);
            tracing::info!(move_id = %rec.id, "{what}: it is ahead of the session's commit, or went another way");
            return Ok(None);
        }
        Err(e) => {
            drop_incoming(repo, &rec.id);
            tracing::info!(move_id = %rec.id, "{what}: {e:#}");
            return Ok(None);
        }
    };
    // Kept before anything there changes: an abort or a restart meanwhile undoes it.
    rec.home = Some(to.clone());
    rec.home_applied = Some(plan.clone());
    rec.applied = false;
    rec.adopted = false;
    ctx.save(rec)?;
    let (hm, p) = (to.clone(), plan.clone());
    let (moves, mid) = (ctx.moves.clone(), rec.id.clone());
    let go_on = move || {
        moves
            .get(&mid)
            .is_some_and(|r| !matches!(r.step, MoveStep::Aborting | MoveStep::Aborted))
    };
    let applied = tokio::task::spawn_blocking(move || {
        git::apply_plan(&hm, &p, &go_on).map(|done| done.then_some(p))
    })
    .await?;
    match applied {
        Ok(Some(a)) => {
            rec.ref_name = to.branch.clone();
            rec.created_branch = false;
            (rec.ff_from, rec.ff_to) = (None, None);
            rec.home_applied = Some(a);
            rec.workdir = Some(top.clone());
            rec.applied = true;
            rec.adopted = adopted;
            rec.detail = None;
            ctx.save(rec)?;
            Ok(Some(top))
        }
        Ok(None) => {
            drop_incoming(repo, &rec.id);
            (rec.home, rec.home_applied) = (None, None);
            ctx.save(rec)?;
            tracing::info!(move_id = %rec.id, "{what}: its branch went another way, or a file it adds is there already");
            Ok(None)
        }
        Err(e) => {
            drop_incoming(repo, &rec.id);
            (rec.home, rec.home_applied) = (None, None);
            ctx.save(rec)?;
            tracing::info!(move_id = %rec.id, "{what}: {e:#}");
            Ok(None)
        }
    }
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
    let cloning = clone::clone(&ctx.clone_root, &project, clone::MOVE_BUDGET);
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
pub(super) fn pick_name(root: &Path, session_id: &str, keep: Option<&str>) -> Result<String> {
    if let Some(k) = keep.filter(|k| std::fs::symlink_metadata(root.join(k)).is_err()) {
        return Ok(k.to_owned());
    }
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

/// The name of the Claude Code worktree (`<repo>/.claude/worktrees/<name>`) the session left on
/// its source, to give its new one the same: `None` for any other folder, or a name that isn't
/// a plain one.
fn source_worktree_name(m: &Manifest, code: &git::CodeState) -> Option<String> {
    let mut top = m.old_cwd.as_path();
    for _ in code.rel_cwd.components() {
        top = top.parent()?;
    }
    let parent = top.parent()?;
    if !parent.ends_with(".claude/worktrees") {
        return None;
    }
    let name = top.file_name()?.to_str()?;
    let plain = !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    plain.then(|| name.to_owned())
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

/// The journal of what copying the whole work tree over a checkout that was here did
/// ([`super::tree::place`]), and the folder its overwritten files are kept in, beside the record.
pub(super) const TREE_JOURNAL: &str = "tree.journal";
pub(super) const OVERWRITTEN: &str = "overwritten";

/// Undo the whole work tree's copy over a checkout that was here (its journal), the files it
/// overwrote put back: `false` when one could not be (the journal and the copies are kept).
fn undo_tree(ctx: &MoveCtx, id: &str) -> bool {
    let ok = restore::undo_journal(&ctx.file(id, TREE_JOURNAL), id);
    if ok {
        let _ = std::fs::remove_dir_all(ctx.file(id, OVERWRITTEN));
    }
    ok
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

/// Drop the bundle's refs the move `name` (its id) fetched.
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
fn undo_half_made(repo: &Path, wt: &Path, before: &[String], move_id: &str) {
    // Only the worktree's own: without its `.git` git would read the checkout above it.
    let branch = std::fs::symlink_metadata(wt.join(".git"))
        .is_ok()
        .then(|| git_out(wt, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok())
        .flatten();
    remove_worktree(repo, wt);
    // Never one checked out elsewhere (another move's, made meanwhile).
    if let Some(b) = branch
        .filter(|b| !before.is_empty() && !before.contains(b) && !checked_out_anywhere(repo, b))
    {
        let _ = git_out(repo, &["update-ref", "-d", &format!("refs/heads/{b}")]);
    }
    drop_incoming(repo, move_id);
}

/// Whether the branch `b` is checked out in any worktree of `repo` (or that can't be read).
fn checked_out_anywhere(repo: &Path, b: &str) -> bool {
    match git_out(repo, &["worktree", "list", "--porcelain"]) {
        Ok(list) => {
            let want = format!("branch refs/heads/{b}");
            list.lines().any(|l| l == want)
        }
        Err(_) => true,
    }
}

/// Claim the new worktree's folder in `root` by making it, empty (an atomic make: a folder
/// that exists already is never taken, so two moves can't share one, and an undo only ever
/// removes its own): `prior` (an earlier try's name, with the branch it was to make) when it
/// is free again; else, beside a main checkout on branch `aside`, [`git::aside_folder`]'s;
/// else [`pick_name`]'s. Returns the name and the branch the move must make for it, if any.
fn claim_folder(
    repo: &Path,
    root: &Path,
    prior: Option<(String, Option<String>)>,
    aside: Option<&str>,
    session_id: &str,
    keep: Option<&str>,
) -> Result<(String, Option<String>)> {
    std::fs::create_dir_all(root).context("making .claude/worktrees")?;
    let claim = |n: &str| -> Result<bool> {
        if !super::record::valid_id(n) {
            bail!("not a worktree name");
        }
        match std::fs::create_dir(root.join(n)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(e).context("making the new worktree's folder"),
        }
    };
    if let Some((n, b)) = prior {
        if claim(&n)? {
            return Ok((n, b));
        }
    }
    for _ in 0..100 {
        let (n, b) = match aside.and_then(|br| git::aside_folder(repo, root, br)) {
            Some(x) => x,
            None => (pick_name(root, session_id, keep)?, None),
        };
        if claim(&n)? {
            return Ok((n, b));
        }
    }
    bail!("no free folder for the new worktree")
}

/// Undo what unpacking made here: the worktree (and its branch, when the move made it), the
/// bundle's refs, the conversation files written, and the move's files.
fn undo(ctx: &MoveCtx, rec: &mut AgentMove) {
    // The whole work tree's copy over a checkout that was here: what it overwrote goes back.
    if !undo_tree(ctx, &rec.id) {
        tracing::warn!(move_id = %rec.id, "a file the move overwrote could not be put back; its old copy is kept");
    }
    if let (Some(h), Some(a)) = (rec.home.take(), rec.home_applied.take()) {
        // Back home: the checkout goes back as it was left (its replaced ignored files keep the
        // session's newer copies).
        if let Some(why) = super::git::undo_home(&h.top, h.branch.as_deref(), &a) {
            tracing::warn!(move_id = %rec.id, "undoing a return home: {why}");
        }
        drop_incoming(&h.top, &rec.id);
        rec.workdir = None;
        rec.applied = false;
        rec.adopted = false;
    } else if let Some(wt) = rec.workdir.clone() {
        // `<repo>/.claude/worktrees/<name>`.
        if let Some(repo) = wt.ancestors().nth(3).map(Path::to_path_buf) {
            // Its bundle's refs, all under the move's id (a home or main checkout it tried
            // first, the new worktree): only this move's.
            drop_incoming(&repo, &rec.id);
            if !rec.applied {
                // Cut off while it was made: its branch, if it made one, is not known yet.
                let before = std::mem::take(&mut rec.branches_before);
                undo_half_made(&repo, &wt, &before, &rec.id);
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
            }
        }
        // What it made is gone: a second undo (an abort after the failure) must not find the
        // folder again, which another move may have claimed since.
        rec.workdir = None;
        rec.created_branch = false;
        rec.new_branch = None;
        rec.applied = false;
        rec.branches_before = Vec::new();
        if let Err(e) = ctx.save(rec) {
            tracing::warn!(move_id = %rec.id, "{e:#}");
        }
    }
    // The commits the move brought ([`super::gitssh`]), and what a source pushed for it.
    if let Some(repo) = rec.incoming_repo.take() {
        drop_incoming(&repo, &rec.id);
        if let Err(e) = ctx.save(rec) {
            tracing::warn!(move_id = %rec.id, "{e:#}");
        }
    }
    super::gitssh::forget_push(&ctx.state_dir, &rec.id, true);
    let _ = std::fs::remove_file(ctx.file(&rec.id, GIT_ANSWER));
    rec.git_ask = false;
    undo_restore(ctx, rec);
    if let Ok(p) = ctx.profile(rec.profile.as_deref()) {
        for f in rec.installed.drain(..) {
            if clean_rel(&f) {
                let _ = std::fs::remove_file(p.dir.join(f));
            }
        }
        if let Some(a) = rec.aside.clone() {
            // The record forgets the installed files first: an undo cut off after this and done
            // again must not delete the conversation put back under their names. (Not saved, it
            // stays under its new id, whole.)
            match ctx.save(rec) {
                Ok(()) => {
                    a.put_back(&p.dir);
                    rec.aside = None;
                }
                Err(e) => tracing::warn!(move_id = %rec.id, kept = %a.id, "{e:#}"),
            }
        }
    }
    let _ = std::fs::remove_dir_all(ctx.file(&rec.id, "d"));
    let _ = std::fs::remove_dir_all(ctx.file(&rec.id, super::inbox::EXT));
    for ext in ["pack", "part", "manifest.json", "unpack.json", NOTE] {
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
    rec.error = Some(super::server_note(&format!(
        "the agent on {} restarted while unpacking",
        ctx.machine
    )));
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
        MoveStep::Running | MoveStep::Done => {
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

/// `MoveFinish` on the target: the server saw the session run here, so the move is over here
/// (`running` to `done`, its detail kept). Done already: reported again. A move whose session
/// isn't running here yet is refused (the server tells it again).
pub fn close(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    let mut rec = ctx.moves.get(id).context("this machine has no such move")?;
    if rec.side != MoveSide::Target {
        bail!("this machine is not the move's target");
    }
    match rec.step {
        MoveStep::Done => {
            ctx.report_again();
            Ok(())
        }
        MoveStep::Running => {
            rec.step = MoveStep::Done;
            rec.error = None;
            ctx.save(&mut rec)
        }
        s => {
            ctx.report_again();
            bail!(
                "the session is not running here yet (the move is {})",
                serde_json::to_value(s)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default()
            )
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
        rec.error = Some(super::server_note(&format!(
            "starting the session on {} failed: {e:#}",
            ctx.machine
        )));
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
                // The source exported it under the conversation it ran there.
                let mut ids = vec![sid.clone()];
                ids.extend(manifest.extra.conversation_id.clone().filter(|i| *i != sid));
                for id in ids {
                    peers.release_session(&id, STANDIN_HOLD, STANDIN_WAIT).await;
                }
            }
            // Kept before the resume: from now on its outcome is unknown until the job is read.
            rec.resume_attempted = true;
            ctx.save(rec)?;
            // As the new branch has it (a reused or fast-forwarded one keeps its own).
            let nc = new_cwd.clone();
            let upstream = tokio::task::spawn_blocking(move || git::upstream_of(&nc))
                .await
                .unwrap_or_default();
            let note = resume_note(&ctx.machine, &manifest, rec, &new_cwd, upstream.as_deref());
            // For the case that it has to be sent again, also by an agent that starts in between.
            let kept = ctx.file(&rec.id, NOTE);
            if let Err(e) = crate::fsutil::atomic_write(&kept, note.as_bytes(), 0o600) {
                tracing::warn!(move_id = %rec.id, "keeping a moved session's first message: {e}");
            }
            // Before its first request. Without it, the session runs on its own model.
            let tuned = manifest.extra.tune.as_ref();
            if let Err(e) = crate::fleet::claude::tune::restore(&prof.dir, &job, tuned) {
                tracing::warn!(move_id = %rec.id, "keeping what fleet_tune set: {e:#}");
            }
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
            drop_incoming(&wt, &rec.id);
        } else if let Some(repo) = wt.ancestors().nth(3) {
            // `<repo>/.claude/worktrees/<name>`: its bundle's refs are no longer needed.
            drop_incoming(repo, &rec.id);
        }
    }
    // Back home: the record of how it left is used up, and a worktree kept for it is its own
    // again. Outside the start above: an agent restarted right after that does it here.
    if let Some(h) = &rec.home {
        if let Err(e) = git::unlock_left(&h.top) {
            tracing::warn!(move_id = %rec.id, "unlocking the session's worktree: {e:#}");
        }
        home::forget(&ctx.state_dir, &rec.session_id);
    }
    // Before it is said to run here, so whoever has another of its ids finds it.
    let others = &manifest.extra.other_ids;
    if !others.is_empty() {
        if let Err(e) = crate::fleet::claude::jobfiles::set_former_ids(&prof.dir, &job, others) {
            tracing::warn!(move_id = %rec.id, "{e:#}");
        }
    }
    let untold = first_message(ctx, prof, rec, &manifest, &job).await;
    if untold.is_none() {
        // An agent that starts again from here on has nothing more to look for.
        let _ = std::fs::remove_file(ctx.file(&rec.id, NOTE));
    }
    let unarmed = verify_schedules(ctx, prof, &manifest, &job).await;
    rec.detail = untold.or(unarmed);
    rec.step = MoveStep::Running;
    ctx.save(rec)?;
    let (cfg, j, extra) = (prof.dir.clone(), job.clone(), manifest.extra.clone());
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || keep_looks(&cfg, &j, &extra)).await {
        tracing::warn!(move_id = %rec.id, "keeping a moved session's pin, colour or order: {e:#}");
    }
    let _ = std::fs::remove_file(ctx.file(&rec.id, "manifest.json"));
    let _ = std::fs::remove_file(ctx.file(&rec.id, NOTE));
    Ok(())
}

/// The session's first message here, kept until it has it.
pub(super) const NOTE: &str = "note";

/// See that the session got its first message, and send it once more if it surely didn't.
///
/// Claude Code gives that message to the process it starts. When that one ends before it has read it,
/// Claude Code starts another 10 s later, without the message, and says so nowhere (docs/spikes.md): the
/// session would sit idle without its handover. `Some`: what to warn of.
async fn first_message(
    ctx: &MoveCtx,
    prof: &MoveProfile,
    rec: &mut AgentMove,
    manifest: &Manifest,
    job: &str,
) -> Option<String> {
    let note = std::fs::read_to_string(ctx.file(&rec.id, NOTE)).ok()?;
    let first = moved_from(&manifest.from_machine, &ctx.machine);
    let (sid, since) = (manifest.session_id.as_str(), rec.created_at);
    let look = async || {
        let (dir, job, sid) = (prof.dir.clone(), job.to_owned(), sid.to_owned());
        let (first, since) = (first.clone(), crate::util::unix_ms(since));
        tokio::task::spawn_blocking(move || given(&dir, &job, &sid, &first, since))
            .await
            .unwrap_or(Given::Unknown)
    };
    let mut deadline = tokio::time::Instant::now() + ctx.timing.first;
    // Once it is: words of its user start a turn without it, and nothing tells the two apart any more.
    let mut lost = false;
    while tokio::time::Instant::now() < deadline {
        let given = look().await;
        lost |= given == Given::Lost;
        match given {
            Given::Read | Given::Stopped => return None,
            // Nothing is sent a third time.
            Given::Lost if !rec.told_again => {
                // Once the process it has now sits idle. What the one before had written is there by then.
                let row = prof.cli.session_row(sid).await;
                let idle = row.is_ok_and(|(r, runs)| runs && r.status == Some(SessionStatus::Idle));
                if idle && look().await == Given::Lost {
                    // Kept before it goes: an agent that ends right after never sends it again.
                    rec.told_again = true;
                    if let Err(e) = ctx.save(rec) {
                        tracing::warn!(move_id = %rec.id, "{e:#}");
                        break;
                    }
                    tracing::warn!(move_id = %rec.id, "the moved session's process ended before it had read its first message: sending it again");
                    if let Err(e) = prof.cli.reply_if_running(sid, &note).await {
                        tracing::warn!(move_id = %rec.id, "sending a moved session its first message again: {e:#}");
                    }
                    deadline = tokio::time::Instant::now() + ctx.timing.first;
                }
            }
            Given::Lost | Given::Unknown => {}
        }
        // Each look at a lost one lists the sessions.
        let rest = if given == Given::Lost { 4 } else { 1 };
        tokio::time::sleep(ctx.timing.first_poll * rest).await;
    }
    match look().await {
        Given::Read | Given::Stopped => None,
        Given::Unknown if !lost && !rec.told_again => {
            // A long conversation that takes its time to come up, say.
            tracing::warn!(move_id = %rec.id, "the moved session has not read its first message yet");
            None
        }
        _ => Some(NOT_TOLD.into()),
    }
}

/// What became of a moved session's first message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Given {
    /// It is in its conversation.
    Read,
    /// It isn't, and the process that was given it is gone.
    Lost,
    /// Somebody stopped the session.
    Stopped,
    Unknown,
}

/// What the files of the session's job say of its message, which begins with `first` and was given to it
/// after `since` (Unix ms).
fn given(dir: &Path, job: &str, sid: &str, first: &str, since: u64) -> Given {
    use crate::fleet::claude::{jobfiles, state};
    // Before the conversation: what a process that ended had written is in it by then.
    let now = state::read(dir, job).and_then(|j| j.state);
    let transcript = conversation::Ids::of(dir, Some(job), sid).ok();
    let transcript = transcript.and_then(|ids| ids.transcript(dir));
    let Some(text) = transcript.and_then(|t| crate::fleet::claude::peek::read_tail(&t)) else {
        return Given::Unknown;
    };
    let read = text.lines().filter(|l| l.contains(first)).any(|l| {
        let row: serde_json::Value = serde_json::from_str(l).unwrap_or_default();
        let at = row["timestamp"].as_str().and_then(state::parse_iso_ms);
        let within = row["attachment"]["type"] == "queued_command";
        (row["type"] == "user" || within) && at.is_some_and(|at| at >= since)
    });
    match now.as_deref() {
        _ if read => Given::Read,
        Some("stopped") => Given::Stopped,
        // Noted before Claude Code is told to.
        _ if jobfiles::stopped_at(dir, job).is_some_and(|at| at >= since) => Given::Stopped,
        // A session started with `--bg` is `working` from the first; these are of a later start.
        Some("crashed" | "resuming" | "starting" | "running") => Given::Lost,
        _ => Given::Unknown,
    }
}

/// How the first message of a session that moved begins.
fn moved_from(from: &str, to: &str) -> String {
    format!("[pooltime] This session moved from {from} to {to}.")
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
    if !path.is_dir() || crate::fleet::claude::tune::alone_in(&path) {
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
pub(super) fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MiB", bytes as f64 / f64::from(1 << 20))
    } else {
        format!("{} KiB", bytes.div_ceil(1024))
    }
}

/// What the last line of [`resume_note`] has: a handover before it can have lines of its own.
pub const NOTE_ENDS: &str = "Your whole work tree came with you, less its git-ignored build output";

/// The first message of the moved session, now on `machine`.
fn resume_note(
    machine: &str,
    m: &Manifest,
    rec: &AgentMove,
    new_cwd: &Path,
    upstream: Option<&str>,
) -> String {
    let mut s = if new_cwd == m.old_cwd {
        format!(
            "{} Your folder is `{}`, the same path as on {}.",
            moved_from(&m.from_machine, machine),
            new_cwd.display(),
            m.from_machine
        )
    } else {
        format!(
            "{} Your folder is now `{}` (was `{}`).",
            moved_from(&m.from_machine, machine),
            new_cwd.display(),
            m.old_cwd.display()
        )
    };
    let was = m.code.as_ref().and_then(|c| c.branch.as_deref());
    match rec.ref_name.as_deref() {
        Some(b) if rec.home.is_some() && rec.adopted => {
            s.push_str(&format!(
                " That is this machine's main checkout of the repo: branch `{b}`, moved up to \
                 your latest commit; all changes are unstaged."
            ));
        }
        Some(b) if rec.home.is_none() && rec.main_aside.is_some() => {
            let why = match rec.main_aside {
                Some(git::MainAside::Ahead) => "is on a newer commit than yours",
                Some(git::MainAside::Apart) => "has commits yours lacks (the two went apart)",
                _ => "has work of its own (changes, or something in progress)",
            };
            let up = upstream
                .map(|u| format!(", tracking `{u}`"))
                .unwrap_or_default();
            s.push_str(&format!(
                " That is a new worktree: this machine's main checkout of the repo, on your \
                 branch, {why}, so it was left as it is. You are on branch `{b}` at your commit{up}; \
                 all changes are unstaged."
            ));
        }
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
        // A few by name; past that only how many (the owner was told which).
        let n = c.other_unpushed.len();
        let which = if n <= 3 {
            format!(
                ": {}",
                c.other_unpushed
                    .iter()
                    .map(|b| format!("`{b}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else {
            String::new()
        };
        s.push_str(&format!(
            " {n} other local branch{} with unpushed commits stayed on {}{which}.",
            if n == 1 { "" } else { "es" },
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
    // The end of the note is found by these words ([`NOTE_ENDS`]).
    s.push_str(&format!(
        " Your whole work tree came with you, less its git-ignored build output, secrets and \
         links. Files outside the work tree did not come: reinstall or rebuild what you need. \
         The job's tmp folder on {0} is deleted; other files outside the work tree stay on {0}.",
        m.from_machine
    ));
    if let Some(w) = rec.restored.as_ref().filter(|w| !w.checkout_env.is_empty()) {
        let list: Vec<String> = w
            .checkout_env
            .iter()
            .map(|(rel, keys)| format!("`{}` ({})", rel.display(), keys.join(", ")))
            .collect();
        s.push_str(&format!(
            " Keys restored from Bitwarden's Deploy collection into your checkout's env files: \
             {}.",
            list.join("; ")
        ));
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
            " Files left behind on {}: {}{}.",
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

/// The target's copy of the source's answer to [`crate::fleet::proto::Command::MoveGitPush`]
/// (`<id>.gitanswer`), while the unpack waits for it.
const GIT_ANSWER: &str = "gitanswer";

/// `MoveGitPushed`: the source's answer to the unpack's ask for the commits on the git remote,
/// kept for the unpack waiting for it ([`wait_answer`]).
pub fn git_pushed(
    ctx: &Arc<MoveCtx>,
    id: &str,
    answer: &crate::fleet::proto::GitPushed,
) -> Result<()> {
    let rec = ctx.moves.get(id).context("this machine has no such move")?;
    if rec.side != MoveSide::Target || rec.finished() {
        bail!("this machine is not waiting for the move's commits");
    }
    write_json(&ctx.file(id, GIT_ANSWER), answer)
}

/// Wait at most `limit` for the source's answer at `path` ([`git_pushed`]).
async fn wait_answer(path: &Path, limit: Duration) -> Option<crate::fleet::proto::GitPushed> {
    let began = std::time::Instant::now();
    loop {
        if let Ok(a) = read_json(path) {
            return Some(a);
        }
        if began.elapsed() >= limit {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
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
        rec.error = Some(super::server_note(&why));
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
    {
        // A restore of the checkout's env keys still running stops before its next file;
        // what it did is undone below.
        ctx.stop_restore(id).await;
        // The conversation still being put in the profile is, then goes.
        let _installed = ctx.installing.lock().await;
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

    fn git(dir: &Path, args: &[&str]) {
        let o = crate::fleet::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }

    #[test]
    fn a_claimed_folder_is_never_claimed_again() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let root = repo.join(".claude/worktrees");
        let sid = "d71e0001-1111-4222-8333-444455556666";
        let claim = |prior: Option<(String, Option<String>)>, aside: Option<&str>| {
            claim_folder(&repo, &root, prior, aside, sid, Some("feat")).unwrap()
        };
        // Two moves beside the main checkout: the first gets `main`, made here, so the second
        // (which would have seen it free a moment before) can't have it.
        assert_eq!(claim(None, Some("main")), ("main".into(), None));
        assert!(root.join("main").is_dir());
        assert_eq!(
            claim(None, Some("main")),
            ("main-moved-1".into(), Some("main-moved-1".into()))
        );
        // An earlier try's name when it is free again, else a new one.
        assert_eq!(
            claim(Some(("other".into(), None)), Some("main")),
            ("other".into(), None)
        );
        assert_eq!(
            claim(Some(("other".into(), None)), Some("main")),
            ("main-moved-2".into(), Some("main-moved-2".into()))
        );
        // Any other move: the source's name, then the moved one.
        assert_eq!(claim(None, None), ("feat".into(), None));
        assert_eq!(claim(None, None), ("moved-d71e0001".into(), None));
    }
    use crate::fleet::claude::activity::LiveCron;

    #[test]
    fn a_worktree_keeps_its_name_and_other_folders_get_none() {
        let mut m = manifest();
        let mut code = git::CodeState {
            top: PathBuf::new(),
            rel_cwd: "sub".into(),
            branch: Some("fix/login".into()),
            head: "0".repeat(40),
            upstream: None,
            remote_url: None,
            github: None,
            wip: None,
            wip_ref: None,
            other_unpushed: Vec::new(),
        };
        m.old_cwd = "/Users/me/git/demo/.claude/worktrees/fix-login/sub".into();
        assert_eq!(
            source_worktree_name(&m, &code).as_deref(),
            Some("fix-login")
        );
        code.rel_cwd = "".into();
        m.old_cwd = "/Users/me/git/demo/.claude/worktrees/fix-login".into();
        assert_eq!(
            source_worktree_name(&m, &code).as_deref(),
            Some("fix-login")
        );
        m.old_cwd = "/Users/me/git/demo".into();
        assert_eq!(source_worktree_name(&m, &code), None);
        m.old_cwd = "/Users/me/git/demo/.claude/worktrees/-x".into();
        assert_eq!(source_worktree_name(&m, &code), None);
        // Taken on the target: the usual `moved-<job>`.
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("fix-login")).unwrap();
        let sid = "8e1b4946-9a00-4707-9744-fc42659b67c7";
        assert_eq!(pick_name(t.path(), sid, Some("free")).unwrap(), "free");
        assert_eq!(
            pick_name(t.path(), sid, Some("fix-login")).unwrap(),
            "moved-8e1b4946"
        );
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
        let note = resume_note("mini-1", &m, &rec, Path::new("/Users/me/git/demo"), None);
        assert!(
            note.starts_with("[pooltime] This session moved from laptop to mini-1. Your folder is `/Users/me/git/demo`, the same path as on laptop."),
            "{note}"
        );
        assert!(!note.contains("(was"), "{note}");
    }

    /// None of it is taken for the owner's words, whatever it quotes; what they wrote after it is.
    #[test]
    fn all_of_the_note_is_known_as_pooltimes() {
        use crate::fleet::ask::without_pooltimes;
        let rec = AgentMove::new("m1", "s", MoveSide::Target, "laptop");
        for prompt in [
            "check CI",
            "Look at the PRs.\n\nMerge those that are green.",
        ] {
            let mut m = manifest();
            m.session_crons[0].prompt = prompt.into();
            let mut handover = None;
            for _ in 0..3 {
                m.handover = handover;
                let note = resume_note("mini-1", &m, &rec, Path::new("/w/demo"), None);
                assert_eq!(without_pooltimes(&note), "", "{note}");
                let more = format!("{note}\npaint it\n\nand the roof");
                assert_eq!(without_pooltimes(&more), "paint it\n\nand the roof");
                // The next one quotes this one.
                handover = Some(format!("I was told: {note}\n- release it"));
            }
        }
    }

    #[test]
    fn the_note_says_what_should_re_arm_and_what_did_not_move() {
        let rec = AgentMove::new("m1", "s", MoveSide::Target, "laptop");
        let mut m = manifest();
        let note = resume_note("mini-1", &m, &rec, Path::new("/Users/me/code/demo"), None);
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
        let note = resume_note("mini-1", &m, &rec, Path::new("/Users/me/code/demo"), None);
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
