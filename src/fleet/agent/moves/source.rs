//! The source's side of a move: wind the session down, stop it, pack it and upload the pack
//! ([`start`]; when the server asks, its files go to the target with rsync over fleet SSH and
//! only their manifest is uploaded, the whole pack staying the fallback: [`super::ship`]); once
//! the target runs it, keep the work in a ref and remove the session here ([`finish`]); or give
//! the move up and run the session here again ([`abort`]).
//!
//! The session is marked as moving from the first step: stops, removals and rewinds are
//! refused, and from the stop on replies too (one would start it again here). A failure after
//! the stop and before the upload starts the session again here (when it was running). After
//! the upload the source never starts it again by itself: only an abort from the server does.

use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use std::time::{Duration, SystemTime};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::record::{HeldCron, Snapshot};
use super::{
    conversation, crons, deps, git, gitssh, home, ignored, pack, ship, stale, transfer, tree,
    AgentMove, MoveCtx, MoveProfile,
};
use crate::fleet::claude::activity::{CronTracker, LiveCron};
use crate::fleet::claude::lock;
use crate::fleet::claude::rewind::{busy, checkout_top};
use crate::fleet::proto::{
    ActivityKind, GitPushed, GitRemote, GitWay, MoveSide, MoveStep, SessionInfo, SessionState,
    SessionStatus,
};

/// The wind-down message, with `$clean` (a sentence and a space, or nothing) before the
/// handover is asked for.
macro_rules! wind_down {
    ($clean:literal) => {
        concat!(
            "This session is about to move to another machine. Finish or stop the current \
             step. Stop the background shells, dev servers and subagents you started. Leave your \
             schedules and loops (CronCreate, /loop) alone: they move with you. ",
            $clean,
            "Then reply with a short handover: what was running, and what you need to start \
             again on the new machine to carry on (for example 'watch CI run 123 for PR 45', \
             'dev server on :3000')."
        )
    };
}

/// What the session is told before it moves (the spec's wording).
pub const WIND_DOWN: &str = wind_down!("");

/// [`WIND_DOWN`] when the whole work tree moves ([`super::tree`]): the session is asked first to
/// clean its build output with the project's own tool, so less has to move.
pub const WIND_DOWN_TREE: &str = wind_down!(
    "Your whole work tree moves with you, so first, if it is quick and safe, clean this \
     project's build output with its own build tool's clean command, such as `cargo clean`, \
     `./gradlew clean` or `swift package clean`. Before you run any other clean script (an \
     npm script, a make target), read what it does, and run it only if it removes build output \
     and nothing else. Never run `git clean -x`, and never delete `.env` files, notes, local \
     settings or untracked project files. If the clean would take more than about 2 minutes \
     or needs downloads, or you are not sure what is safe to remove, skip the cleaning. "
);

/// The wind-down message for a move of the whole work tree (`tree`) or not.
pub fn wind_down_text(tree: bool) -> &'static str {
    if tree {
        WIND_DOWN_TREE
    } else {
        WIND_DOWN
    }
}

/// How the wind-down message starts: its user row in the transcript is found by it.
const WIND_DOWN_START: &str = "This session is about to move to another machine.";

/// How long the stop waits for a reply's restart of the session to end (a restart is given up
/// after 180 s).
const RESTART_HOLD: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(2)
} else {
    std::time::Duration::from_secs(200)
};

/// The longest reason a session is given for a move called off.
const REASON_MAX: usize = 300;

/// How often the upload's progress is written into the move's detail, at most.
pub(crate) const PROGRESS_EVERY: std::time::Duration = if cfg!(test) {
    std::time::Duration::ZERO
} else {
    std::time::Duration::from_secs(3)
};

/// The longest handover carried, in characters.
pub const HANDOVER_MAX: usize = 2000;

/// The most skipped files reported.
const SKIPPED_MAX: usize = 50;

/// [`crate::fleet::proto::Command::MoveStart`].
#[derive(Clone, Debug)]
pub struct StartCmd {
    pub move_id: String,
    pub session_id: String,
    pub to: String,
    pub force: bool,
    /// Carry the session's dependencies outside its checkout ([`super::deps`]).
    pub deps: bool,
    /// Copy the files with rsync over fleet SSH ([`super::ship`]), the pack the fallback.
    pub rsync: bool,
    /// Move the whole work tree ([`super::tree`]) and ask the session to clean first.
    pub tree: bool,
    /// Send the commits with git ([`super::gitssh`]), the pack carrying only the uncommitted
    /// work.
    pub git: Option<crate::fleet::proto::GitPlan>,
}

/// The source's steps up to the upload.
pub fn before_upload(s: MoveStep) -> bool {
    matches!(
        s,
        MoveStep::Requested
            | MoveStep::WindingDown
            | MoveStep::Stopping
            | MoveStep::Packing
            | MoveStep::Uploading
    )
}

/// `MoveStart`: start moving the session (in `profile`) away, in the background. A move this
/// agent has already ended is refused; one under way, or past its upload, is reported again.
pub fn start(ctx: &Arc<MoveCtx>, profile: &str, cmd: StartCmd) -> Result<()> {
    match ctx.moves.get(&cmd.move_id) {
        Some(r) if r.side != MoveSide::Source => {
            ctx.report_again();
            bail!("this machine is not the move's source")
        }
        Some(r) if r.finished() => {
            ctx.report_again();
            bail!("the move already ended here ({})", step_word(r.step))
        }
        Some(r) => {
            if before_upload(r.step) {
                carry_on(ctx, &r.id)?;
            }
            ctx.report_again();
            Ok(())
        }
        None => {
            let mut rec = AgentMove::new(&cmd.move_id, &cmd.session_id, MoveSide::Source, &cmd.to);
            rec.profile = Some(profile.to_owned());
            rec.force = cmd.force;
            rec.carry_deps = cmd.deps;
            rec.rsync = cmd.rsync;
            rec.tree = cmd.tree;
            rec.git = cmd.git;
            ctx.save(&mut rec)?;
            carry_on(ctx, &cmd.move_id)
        }
    }
}

/// Run (or carry on) the steps up to the upload, unless they are running.
pub fn carry_on(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    let (c, i) = (ctx.clone(), id.to_owned());
    ctx.spawn(id, async move { drive(&c, &i).await });
    Ok(())
}

async fn drive(ctx: &Arc<MoveCtx>, id: &str) {
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    let prof = match ctx.profile(rec.profile.as_deref()) {
        Ok(p) => p.clone(),
        Err(e) => return fail(ctx, None, &mut rec, e).await,
    };
    if let Err(e) = steps(ctx, &prof, &mut rec).await {
        fail(ctx, Some(&prof), &mut rec, e).await;
    }
}

/// The session's folder per its row.
pub(super) fn folder_of(row: &SessionInfo) -> Option<PathBuf> {
    let f = if row.cwd.is_empty() {
        &row.project_dir
    } else {
        &row.cwd
    };
    (!f.is_empty()).then(|| PathBuf::from(f))
}

async fn steps(ctx: &Arc<MoveCtx>, prof: &MoveProfile, rec: &mut AgentMove) -> Result<()> {
    let sid = rec.session_id.clone();
    loop {
        match rec.step {
            MoveStep::Requested | MoveStep::WindingDown => {
                let (row, running) = prof
                    .cli
                    .session_row(&sid)
                    .await
                    .context("finding the session")?;
                let cwd = folder_of(&row)
                    .filter(|f| f.is_dir())
                    .context("the session's folder is not on this machine")?;
                rec.job_id = Some(row.job_id.clone());
                rec.workdir = Some(cwd.clone());
                rec.was_running = running;
                // Before anything is said to the session or stopped: a checkout that can't
                // move fails the move with the session untouched (packing checks again).
                let c = cwd.clone();
                let top = tokio::task::spawn_blocking(move || checkout_refusal(&c)).await??;
                if rec.tree && rec.step == MoveStep::Requested {
                    // The whole tree can't go with another checkout inside it, nor with env
                    // keys Deploy can't give back as they are here.
                    let (t, read) = (top.clone(), ctx.deploy.clone());
                    tokio::task::spawn_blocking(move || -> Result<()> {
                        let g = tree::gather(&t)?;
                        if let Some(why) = g.refusal() {
                            bail!("{why}");
                        }
                        if let Some(why) = tree::deploy_refusal(&t, &g.env_files, &|| read()) {
                            bail!("{why}");
                        }
                        Ok(())
                    })
                    .await??;
                }
                if rec.carry_deps && rec.step == MoveStep::Requested {
                    // Before the session is told: the home folders that would make the pack
                    // too big for the server are left out (the biggest first), and the env
                    // keys it uses are compared with Deploy's (if that is quick). With rsync
                    // there is no pack to fit (the overall limit is checked when the files are
                    // picked).
                    let rsync = use_rsync(ctx, rec);
                    let caps = if rsync {
                        deps::Caps::RSYNC
                    } else {
                        deps::Caps::PACK
                    };
                    let (cfg, s, home, t, c, profiles, read) = (
                        prof.dir.clone(),
                        sid.clone(),
                        ctx.home.clone(),
                        top.clone(),
                        cwd.clone(),
                        ctx.profile_dirs(),
                        ctx.deploy_compare.clone(),
                    );
                    let (left_out, differs) = tokio::task::spawn_blocking(move || {
                        let mut found = deps_of(&cfg, &s, &home, &t, &c, &profiles, caps)?;
                        let before: Vec<PathBuf> =
                            found.deps.folders.iter().map(|f| f.path.clone()).collect();
                        if !rsync {
                            fit_pack(&mut found, &cfg, &s);
                        }
                        let left_out: Vec<PathBuf> = before
                            .into_iter()
                            .filter(|b| !found.deps.folders.iter().any(|f| f.path == *b))
                            .collect();
                        let differs = deploy_differs(&found.deps, &home, read, COMPARE_WITHIN);
                        anyhow::Ok((left_out, differs))
                    })
                    .await??;
                    rec.deps_left_out = left_out;
                    rec.deps_not_compared = differs.is_none();
                    rec.deps_differs = differs.unwrap_or_default();
                }
                rec.step = MoveStep::WindingDown;
                rec.detail = None;
                if rec.snapshot.is_none() {
                    // What it has going before it is told anything (or, forced, stopped).
                    let (cfg, s, job, c) = (
                        prof.dir.clone(),
                        sid.clone(),
                        rec.job_id.clone(),
                        cwd.clone(),
                    );
                    rec.snapshot = Some(
                        tokio::task::spawn_blocking(move || {
                            snapshot(&cfg, &s, job.as_deref(), &c, &top)
                        })
                        .await?,
                    );
                }
                ctx.save(rec)?;
                // Told already (the agent restarted while it wound down): only waited for.
                let wind = rec.wind_down_sent || needs_wind_down(&row, &prof.dir, &sid, &cwd).await;
                if !rec.force && running && wind {
                    rec.detail = Some("waiting for the session to wind down".into());
                    ctx.save(rec)?;
                    rec.handover = wind_down(ctx, prof, rec).await?;
                    rec.detail = None;
                }
                rec.step = MoveStep::Stopping;
                ctx.save(rec)?;
            }
            MoveStep::Stopping => {
                let job = rec
                    .job_id
                    .clone()
                    .context("the session's job is not known")?;
                {
                    // With the session's lock: a reply under way finishes first, and one after
                    // sees the session stopped (it is marked so already) and is refused.
                    let key = prof.cli.canonical_id(&sid).await;
                    let _turn = lock::wait(&key)
                        .await
                        .map_err(|_| anyhow::anyhow!("a reply to the session did not finish"))?;
                    // A reply's restart going on in the background would bring it back.
                    lock::wait_restarts(&key, RESTART_HOLD).await?;
                    let running = match prof.cli.session_row(&sid).await {
                        Ok((_, r)) => r,
                        Err(_) => rec.was_running,
                    };
                    if running {
                        if let (Some(snap), Some(j)) =
                            (rec.snapshot.as_mut(), rec.job_id.as_deref())
                        {
                            snap.wakeup_pending |= wakeup_pending(&prof.dir, j);
                        }
                        prof.cli.stop(&job).await.context("stopping the session")?;
                    }
                }
                if rec.held_crons.is_empty() {
                    hold_main_crons(ctx, rec)?;
                }
                rec.step = MoveStep::Packing;
                ctx.save(rec)?;
            }
            MoveStep::Packing => {
                if rec.rsync && rec.rsync_skipped.is_none() && ctx.ship.is_none() {
                    rec.rsync_skipped =
                        Some("rsync or ssh is missing here, or [shell] is off here".into());
                }
                let farm = use_rsync(ctx, rec).then(|| ctx.file(&rec.id, FARM));
                rec.rsync_done = false;
                let (cfg, r, home) = (prof.dir.clone(), rec.clone(), ctx.home.clone());
                let profiles = ctx.profile_dirs();
                let deploy = Some(ctx.deploy.clone());
                let pack_max = ctx.timing.pack_max;
                let (machine, out, bundle, carried) = (
                    ctx.machine.clone(),
                    ctx.file(&rec.id, "pack"),
                    ctx.file(&rec.id, "bundle"),
                    ctx.file(&rec.id, CARRIED),
                );
                let held = ctx.packing.clone().lock_owned().await;
                let packed = tokio::task::spawn_blocking(move || {
                    let _held = held;
                    let places = PackPlaces {
                        cfg: &cfg,
                        home: &home,
                        deploy,
                        profiles: &profiles,
                        pack_max,
                    };
                    make_pack(
                        &places,
                        &r,
                        &machine,
                        &out,
                        &bundle,
                        &carried,
                        farm.as_deref(),
                    )
                })
                .await?;
                let packed = match packed {
                    Err(e) if e.downcast_ref::<ship::Fallback>().is_some() => {
                        // The files can't go with rsync: packed whole instead.
                        tracing::info!(move_id = %rec.id, "sending the pack instead of rsync: {e:#}");
                        let _ = std::fs::remove_dir_all(ctx.file(&rec.id, FARM));
                        rec.rsync_skipped = Some(ship::reason(&e));
                        ctx.save(rec)?;
                        continue;
                    }
                    r => r?,
                };
                // What became of the carried home folders here is settled only once the target
                // has them ([`stale::after_move`]); without the list nothing is touched.
                let homes = ctx.file(&rec.id, stale::HOMES);
                match packed.homes.filter(|h| !h.folders.is_empty()) {
                    Some(h) => {
                        let written = serde_json::to_vec(&h)
                            .map_err(std::io::Error::other)
                            .and_then(|b| crate::fsutil::atomic_write(&homes, &b, 0o600));
                        if let Err(e) = written {
                            tracing::warn!(move_id = %rec.id, "the carried home folders will be left as they are here: {e}");
                            let _ = std::fs::remove_file(&homes);
                        }
                    }
                    None => _ = std::fs::remove_file(&homes),
                }
                if let Some(plan) = rec.git.clone() {
                    // The commits: pushed where they must go, or left for the target to fetch;
                    // the pack's bundle is the safety net.
                    rec.git_bundle = packed.commits_in_pack;
                    rec.detail = Some("sending the commits".into());
                    ctx.save(rec)?;
                    let top = checkout_top(rec.workdir.as_deref().unwrap_or(Path::new("")))
                        .ok()
                        .flatten();
                    let note = match top {
                        Some(top) => {
                            gitssh::send(
                                ctx.ship.as_deref(),
                                &ctx.file(&rec.id, GIT_SSH_DIR),
                                &ctx.state_dir,
                                &rec.peer,
                                &rec.id,
                                &packed.code,
                                &top,
                                &plan,
                                gitssh::Carried {
                                    seen: packed.seen_on_remote,
                                    in_pack: packed.commits_in_pack,
                                },
                                Box::new(move_over(ctx, &rec.id)),
                            )
                            .await
                        }
                        None => "the commits go in the pack".into(),
                    };
                    rec.detail = None;
                    rec.git_note = Some(note);
                }
                rec.sent = packed.sent;
                rec.deps_summary = packed.deps_summary;
                rec.ref_name = packed.code.wip_ref.clone();
                rec.warning = unpushed_warning(&packed.code.other_unpushed);
                rec.code = Some(packed.code);
                rec.cron_ids = packed.cron_ids;
                rec.skipped = packed.skipped;
                rec.step = MoveStep::Uploading;
                ctx.save(rec)?;
            }
            MoveStep::Uploading => {
                let file = ctx.file(&rec.id, "pack");
                let farm = ctx.file(&rec.id, FARM);
                let rsync = use_rsync(ctx, rec) && !rec.rsync_done;
                if !file.is_file() || (rsync && !farm.is_dir()) {
                    // Cut off before (an agent restart): pack it again.
                    rec.step = MoveStep::Packing;
                    continue;
                }
                if rsync {
                    if let Err(e) = send_files(ctx, rec, &farm).await {
                        // Whatever went wrong, the whole pack goes instead.
                        tracing::warn!(move_id = %rec.id, error = %format!("{e:#}"), "rsync over ssh failed; sending the pack");
                        let _ = std::fs::remove_dir_all(&farm);
                        let _ = std::fs::remove_file(&file);
                        rec.rsync_skipped = Some(ship::reason(&e));
                        rec.step = MoveStep::Packing;
                        rec.detail = None;
                        ctx.save(rec)?;
                        continue;
                    }
                    let _ = std::fs::remove_dir_all(&farm);
                    rec.rsync_done = true;
                    ctx.save(rec)?;
                }
                rec.detail = Some(if rec.rsync_done {
                    "uploading the manifest".into()
                } else {
                    "uploading the pack".into()
                });
                ctx.save(rec)?;
                let mid = rec.id.clone();
                let mut last = std::time::Instant::now();
                let mut progress = |done: u64, total: u64| {
                    if last.elapsed() >= PROGRESS_EVERY {
                        last = std::time::Instant::now();
                        rec.detail = Some(format!("uploading {}", transfer::percent(done, total)));
                        let _ = ctx.save(rec);
                    }
                };
                let pack = transfer::upload_pack(&ctx.link, &mid, &file, &mut progress)
                    .await
                    .context("uploading the pack")?;
                // A reply's restart that went on in the background (or anything else) may
                // have started it again here: then it is not moved, and stays running.
                match prof.cli.session_row(&sid).await {
                    Ok((_, true)) => bail!("the session started again during the move"),
                    Ok(_) => {}
                    Err(e) => return Err(e.context("checking the session is still stopped")),
                }
                rec.pack = Some(pack);
                rec.step = MoveStep::Uploaded;
                rec.detail = [
                    rec.deps_summary.clone(),
                    how_sent(rec),
                    rec.git_note.clone(),
                    rec.warning.clone(),
                ]
                .into_iter()
                .flatten()
                .reduce(|a, b| format!("{a}; {b}"));
                ctx.save(rec)?;
                let _ = std::fs::remove_file(&file);
                return Ok(());
            }
            _ => return Ok(()),
        }
    }
}

/// The extension of the folder of links a move's files are sent from with rsync (`<id>.out`).
const FARM: &str = "out";
/// The extension of the folder the move's SSH config is written into (`<id>.ssh`).
const SSH_DIR: &str = "ssh";
/// The same for git's push over ssh (`<id>.gitssh`).
const GIT_SSH_DIR: &str = "gitssh";
/// How often the detail of an rsync under way is written again (its time so far).
const RSYNC_DETAIL_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(30)
};

/// Whether the move's files go with rsync over fleet SSH: the server asked, this agent can,
/// and nothing has made it fall back to the pack.
fn use_rsync(ctx: &MoveCtx, rec: &AgentMove) -> bool {
    rec.rsync && rec.rsync_skipped.is_none() && ctx.ship.is_some()
}

/// What the upload's detail says of how the files went, when rsync was asked for.
fn how_sent(rec: &AgentMove) -> Option<String> {
    if !rec.rsync {
        return None;
    }
    Some(match (&rec.rsync_skipped, rec.rsync_done) {
        (None, true) => "files copied with rsync over ssh".into(),
        (Some(why), _) => format!("sent as a pack: {why}"),
        (None, false) => return None,
    })
}

/// Copy the gathered files (`farm`) into the target's inbox with rsync over fleet SSH, the
/// move's detail saying how long it has taken so far.
async fn send_files(ctx: &MoveCtx, rec: &mut AgentMove, farm: &Path) -> Result<()> {
    let ship = ctx
        .ship
        .clone()
        .ok_or_else(|| ship::Fallback("rsync is not set up here".into()))?;
    let sent = rec.sent.clone().unwrap_or_default();
    let what = format!(
        "copying {} file{} ({}) to {} with rsync over ssh",
        sent.files,
        if sent.files == 1 { "" } else { "s" },
        ship::size_word(sent.bytes),
        rec.peer
    );
    rec.detail = Some(what.clone());
    ctx.save(rec)?;
    let dir = ctx.file(&rec.id, SSH_DIR);
    let (peer, id) = (rec.peer.clone(), rec.id.clone());
    let started = std::time::Instant::now();
    let res = {
        let send = ship.send(&dir, &peer, &id, farm);
        tokio::pin!(send);
        loop {
            tokio::select! {
                r = &mut send => break r,
                () = tokio::time::sleep(RSYNC_DETAIL_EVERY) => {
                    let mins = started.elapsed().as_secs() / 60;
                    rec.detail = Some(format!("{what} ({mins} min so far)"));
                    let _ = ctx.save(rec);
                }
            }
        }
    };
    let _ = std::fs::remove_dir_all(&dir);
    res
}

/// Leave out the biggest home folders `found` carries until they fit the pack, with the
/// session's conversation (in the profile at `cfg`), before the pack is made.
pub(super) fn fit_pack(found: &mut deps::Found, cfg: &Path, sid: &str) {
    let conv = conversation::files(cfg, sid);
    let rest = deps::compressed_size(conv.iter().map(|(p, _)| p.as_path()));
    found.fit(pack::PACK_MAX.saturating_sub(rest + PACK_MARGIN));
}

/// Refuse a session folder whose checkout can't move: not in one, or in the middle of a
/// rebase, merge and the like ([`git::refuse_reason`]).
pub(super) fn checkout_refusal(cwd: &Path) -> Result<PathBuf> {
    let top = checkout_top(cwd)?.context(
        "the session's folder is not in a git checkout; moving such a session is not supported",
    )?;
    if let Some(why) = git::refuse_reason(&top) {
        bail!("{why}");
    }
    Ok(top)
}

/// Whether the session should be told to wind down: working, background work, or schedules.
async fn needs_wind_down(row: &SessionInfo, cfg: &Path, sid: &str, cwd: &Path) -> bool {
    let a = row.activity.as_ref();
    if busy(row)
        || a.is_some_and(|a| {
            a.wake_pending || matches!(a.kind, ActivityKind::Background | ActivityKind::Scheduled)
        })
    {
        return true;
    }
    let (cfg, sid, cwd) = (cfg.to_path_buf(), sid.to_owned(), cwd.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let top = checkout_top(&cwd)
            .ok()
            .flatten()
            .unwrap_or_else(|| cwd.clone());
        !live_crons(&cfg, &sid).is_empty()
            || !crons::take_from(&crons::places(&cwd, &top), &sid).is_empty()
    })
    .await
    .unwrap_or(true)
}

/// The session's live crons per its transcript.
fn live_crons(cfg: &Path, sid: &str) -> Vec<LiveCron> {
    let Some(t) = conversation::find(cfg, sid) else {
        return Vec::new();
    };
    let Ok(f) = std::fs::File::open(t) else {
        return Vec::new();
    };
    let mut tracker = CronTracker::default();
    for line in std::io::BufReader::new(f)
        .split(b'\n')
        .map_while(|l| l.ok())
    {
        tracker.feed(&line);
    }
    tracker.live_jobs()
}

/// Tell the session to wind down (unless it was told already: an agent restarted meanwhile)
/// and wait (up to the limit) until it answered and is idle with nothing but wake-ups pending;
/// its last text after the message is the handover.
async fn wind_down(
    ctx: &MoveCtx,
    prof: &MoveProfile,
    rec: &mut AgentMove,
) -> Result<Option<String>> {
    let sid = rec.session_id.clone();
    let sid = sid.as_str();
    if !rec.wind_down_sent {
        let (cfg, s) = (prof.dir.clone(), sid.to_owned());
        let mark = tokio::task::spawn_blocking(move || {
            conversation::find(&cfg, &s)
                .and_then(|t| std::fs::metadata(t).ok())
                .map_or(0, |m| m.len())
        })
        .await
        .unwrap_or(0);
        // Kept before it is sent: a restart right after never sends it twice. (A send that
        // fails costs at most a needless "cancelled" message.)
        rec.wind_down_sent = true;
        rec.wind_down_mark = mark;
        ctx.save(rec)?;
        prof.cli
            .reply_session(sid, wind_down_text(rec.tree))
            .await
            .context("telling the session to wind down")?;
    }
    let mark = rec.wind_down_mark;
    let deadline = tokio::time::Instant::now() + ctx.timing.wind_down;
    loop {
        tokio::time::sleep(ctx.timing.poll).await;
        let (cfg, s) = (prof.dir.clone(), sid.to_owned());
        let answered = tokio::task::spawn_blocking(move || {
            conversation::find(&cfg, &s).and_then(|t| answer_after(&t, mark))
        })
        .await
        .ok()
        .flatten();
        if let Some(handover) = answered {
            if let Ok((row, _)) = prof.cli.session_row(sid).await {
                if turn_over(&row) {
                    return Ok(handover);
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "the session did not wind down within {} minutes; it was left running",
                ctx.timing.wind_down.as_secs().div_ceil(60)
            );
        }
    }
}

/// Whether the session's turn is over, after its handover: not busy, or `blocked` while its
/// process sits idle, not at a prompt. Claude Code labels a session blocked when its last reply
/// reads as waiting on the user, and a handover ("wait for instructions there") often does; a
/// real question or permission prompt shows as waiting, and stays busy.
fn turn_over(row: &SessionInfo) -> bool {
    !busy(row) || (row.state == SessionState::Blocked && row.status == Some(SessionStatus::Idle))
}

/// Whether the transcript row `v` is the user's message holding the wind-down text: a user
/// row, or the `queued_command` attachment row of one sent while the session was working.
fn is_wind_down(v: &serde_json::Value) -> bool {
    let content = match v.get("type").and_then(|t| t.as_str()) {
        Some("user") => v.get("message").and_then(|m| m.get("content")),
        // Delivered while it was working: Claude Code records the message as a queued command
        // handed to it mid-turn (see `crate::fleet::claude::transcript`).
        Some("attachment") => v.get("attachment").and_then(|a| {
            (a.get("type").and_then(|t| t.as_str()) == Some("queued_command"))
                .then(|| a.get("prompt"))
                .flatten()
        }),
        _ => None,
    };
    match content {
        Some(serde_json::Value::String(t)) => t.contains(WIND_DOWN_START),
        Some(serde_json::Value::Array(blocks)) => blocks.iter().any(|b| {
            b.get("type").and_then(|t| t.as_str()) == Some("text")
                && b.get("text")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t.contains(WIND_DOWN_START))
        }),
        _ => false,
    }
}

/// `Some` once the transcript has, after byte `mark`, the wind-down message as a user row and
/// an answer after it: the answer's last text (cut to [`HANDOVER_MAX`] characters), when it has
/// one.
fn answer_after(transcript: &Path, mark: u64) -> Option<Option<String>> {
    let mut f = std::fs::File::open(transcript).ok()?;
    f.seek(SeekFrom::Start(mark)).ok()?;
    let mut asked = false;
    let mut answered = false;
    let mut last = None;
    for line in std::io::BufReader::new(f)
        .split(b'\n')
        .map_while(|l| l.ok())
    {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("isSidechain").and_then(|s| s.as_bool()) == Some(true) {
            continue;
        }
        if is_wind_down(&v) {
            // Only what came after the message answers it.
            asked = true;
            answered = false;
            last = None;
            continue;
        }
        if !asked || v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
            continue;
        }
        answered = true;
        let text: Vec<&str> = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .into_iter()
            .flatten()
            .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        if !text.is_empty() {
            last = Some(text.join("\n"));
        }
    }
    answered.then(|| {
        last.map(|t| {
            if t.chars().count() > HANDOVER_MAX {
                let mut cut: String = t.chars().take(HANDOVER_MAX - 1).collect();
                cut.push('…');
                cut
            } else {
                t
            }
        })
    })
}

/// The session's live session-only crons per its transcript at `transcript`.
fn session_crons_in(transcript: &Path) -> Vec<LiveCron> {
    let mut t = CronTracker::default();
    if let Ok(f) = std::fs::File::open(transcript) {
        for line in std::io::BufReader::new(f)
            .split(b'\n')
            .map_while(|l| l.ok())
        {
            t.feed(&line);
        }
    }
    t.live_jobs().into_iter().filter(|c| !c.durable).collect()
}

/// A durable cron's entry as a [`LiveCron`] (for the lists the resume note gives).
fn as_live(t: &crons::DurableTask) -> LiveCron {
    let field = |k: &str| {
        t.rest
            .get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned()
    };
    LiveCron {
        id: Some(t.id.clone()),
        cron: field("cron"),
        prompt: field("prompt"),
        recurring: t
            .rest
            .get("recurring")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        durable: true,
    }
}

/// Whether job `job`'s `state.json` says a self-paced loop's wake-up is pending.
fn wakeup_pending(cfg: &Path, job: &str) -> bool {
    crate::fleet::claude::state::read(cfg, job)
        .and_then(|s| s.in_flight)
        .is_some_and(|f| f.kinds.iter().any(|k| k == "scheduled_wakeup"))
}

/// What the session has going now (in the checkout whose top is `top`): its running commands,
/// its live crons (session-only and durable) and a pending loop wake-up.
fn snapshot(cfg: &Path, sid: &str, job: Option<&str>, cwd: &Path, top: &Path) -> Snapshot {
    let transcript = conversation::find(cfg, sid);
    let mut crons: Vec<LiveCron> = transcript
        .as_deref()
        .map(session_crons_in)
        .unwrap_or_default();
    crons.extend(
        crons::take_from(&crons::places(cwd, top), sid)
            .iter()
            .map(|(_, t)| as_live(t)),
    );
    Snapshot {
        in_flight: transcript
            .as_deref()
            .map(conversation::in_flight)
            .unwrap_or_default(),
        crons,
        wakeup_pending: job.is_some_and(|j| wakeup_pending(cfg, j)),
    }
}

/// The recurring crons of `before` (the snapshot's) that are gone from `now`: the session
/// cancelled them while it wound down. A one-shot is never listed: one that fired meanwhile is
/// gone from a durable file by itself (the transcript's tracker, which only reads `CronCreate`
/// and `CronDelete`, keeps it either way).
fn cancelled(before: &[LiveCron], now: &[LiveCron]) -> Vec<LiveCron> {
    let same = |a: &LiveCron, b: &LiveCron| match (&a.id, &b.id) {
        (Some(x), Some(y)) => x == y,
        _ => a.durable == b.durable && a.cron == b.cron && a.prompt == b.prompt,
    };
    before
        .iter()
        .filter(|b| b.recurring && !now.iter().any(|n| same(b, n)))
        .cloned()
        .collect()
}

/// Whether `top` is a main checkout (not a linked worktree).
fn main_checkout(top: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    super::git_out(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .is_ok_and(|c| canon(Path::new(&c)) == canon(&top.join(".git")))
}

/// For a session in a main checkout (which stays after the move, so any session started there
/// would run them): take its durable crons out of the files now, kept in the record first, so
/// they are put back if the move fails.
fn hold_main_crons(ctx: &MoveCtx, rec: &mut AgentMove) -> Result<()> {
    let Some(cwd) = rec.workdir.clone().filter(|c| c.is_dir()) else {
        return Ok(());
    };
    let Ok(Some(top)) = checkout_top(&cwd) else {
        return Ok(());
    };
    if !main_checkout(&top) {
        return Ok(());
    }
    let held = crons::take_from(&crons::places(&cwd, &top), &rec.session_id);
    if held.is_empty() {
        return Ok(());
    }
    rec.held_crons = held
        .into_iter()
        .map(|(dir, task)| HeldCron { dir, task })
        .collect();
    ctx.save(rec)?;
    for h in &rec.held_crons {
        crons::remove_from(&h.dir, std::slice::from_ref(&h.task.id))
            .context("holding the session's durable schedules")?;
    }
    Ok(())
}

/// Put the durable crons held at the stop back in their files (the move did not happen).
fn restore_held_crons(rec: &mut AgentMove) {
    for h in std::mem::take(&mut rec.held_crons) {
        if let Err(e) = crons::restore(&h.dir, std::slice::from_ref(&h.task)) {
            tracing::warn!(move_id = %rec.id, "putting a durable schedule back: {e:#}");
        }
    }
}

/// The extension of the list of ignored files a move's pack carried (`<id>.carried`).
const CARRIED: &str = "carried";
/// The extension of the folder the ignored files it did not carry are kept in (`<id>.left`).
const LEFT: &str = "left";

/// The ignored files a pack carried, and when they were picked (one changed after that is
/// kept like one not carried).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Carried {
    at: Option<SystemTime>,
    files: Vec<PathBuf>,
    /// A whole-tree move ([`tree`]): every file or folder kept here when it cleans up (what was
    /// left, not build output), instead of looking through the ignored files again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    keep: Option<Vec<PathBuf>>,
    /// A whole-tree move: the untracked files left out of the WIP commit (secrets).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unsent: Vec<PathBuf>,
}

/// The owner's warning about other local branches with unpushed commits, which stay here.
fn unpushed_warning(branches: &[String]) -> Option<String> {
    const SHOWN: usize = 5;
    if branches.is_empty() {
        return None;
    }
    let mut list = branches
        .iter()
        .take(SHOWN)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if branches.len() > SHOWN {
        list.push_str(&format!(" and {} more", branches.len() - SHOWN));
    }
    Some(format!(
        "other branches with unpushed commits stay on this machine, not moved: {list}"
    ))
}

/// The `--model` and `--effort` the session's job was started with.
#[derive(Debug, Default, PartialEq, Eq)]
struct LaunchFlags {
    model: Option<String>,
    effort: Option<String>,
}

/// [`LaunchFlags`] of job `job` in the profile at `cfg`: its `state.json`'s `respawnFlags`.
fn launch_flags(cfg: &Path, job: &str) -> LaunchFlags {
    crate::fleet::claude::jobfiles::job_path(cfg, job)
        .and_then(|p| std::fs::read(p.join("state.json")).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .map(|v| flags_of(&v))
        .unwrap_or_default()
}

/// [`LaunchFlags`] from a `state.json`'s `respawnFlags` (`["--model", "opus", …]` or
/// `--model=opus`).
fn flags_of(state: &serde_json::Value) -> LaunchFlags {
    let args: Vec<&str> = state
        .get("respawnFlags")
        .and_then(|f| f.as_array())
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str())
        .collect();
    let value = |flag: &str| -> Option<String> {
        let eq = format!("{flag}=");
        let mut found = None;
        for (i, a) in args.iter().enumerate() {
            if *a == flag {
                found = args.get(i + 1).map(|v| (*v).to_owned());
            } else if let Some(v) = a.strip_prefix(&eq) {
                found = Some(v.to_owned());
            }
        }
        found.filter(|v| !v.is_empty() && !v.starts_with('-'))
    };
    LaunchFlags {
        model: value("--model"),
        effort: value("--effort"),
    }
}

/// What [`make_pack`] made.
struct Packed {
    code: git::CodeState,
    cron_ids: Vec<String>,
    skipped: Vec<crate::fleet::proto::Skipped>,
    /// What goes with the session from outside its checkout, for the owner.
    deps_summary: Option<String>,
    /// What was gathered to send with rsync (none for a whole pack).
    sent: Option<pack::Sent>,
    /// The home folders it carries, as sent.
    homes: Option<stale::Carried>,
    /// The commits go with git and `git ls-remote` showed the session's commit on the git
    /// remote: the pack carries only the work in progress, not the commits' bundle.
    seen_on_remote: bool,
    /// The pack (or rsync) carries the commits' bundle.
    commits_in_pack: bool,
}

/// Room kept in a pack for its code bundle and ignored files when home folders are fitted in
/// before the wind-down (the pack is checked again when it is made).
const PACK_MARGIN: u64 = 16 << 20;

/// What the session (in the profile at `cfg`) depends on outside its checkout `top`.
pub(super) fn deps_of(
    cfg: &Path,
    sid: &str,
    home: &Path,
    top: &Path,
    cwd: &Path,
    profiles: &[PathBuf],
    caps: deps::Caps,
) -> Result<deps::Found> {
    let transcript =
        conversation::find(cfg, sid).context("the session's transcript is not on this machine")?;
    deps::detect_with(
        &transcript,
        &deps::Places {
            home,
            top,
            cwd,
            cfg,
            profiles,
        },
        caps,
    )
}

/// The longest a source waits to compare a session's env keys with Deploy's (before the
/// session is told anything).
const COMPARE_WITHIN: Duration = Duration::from_secs(20);

/// The env keys the session uses whose value in Deploy (read with `read`) differs from the one
/// in its env file here: names only, the values compared by hash in memory and never kept.
/// `None` (not compared) when Deploy can't be read here (no login for the fleet, `bw` busy, an
/// error) or reading it takes longer than `within` (the read is left to finish on its own).
fn deploy_differs(
    d: &deps::Deps,
    home: &Path,
    read: super::DeployRead,
    within: Duration,
) -> Option<Vec<String>> {
    let wanted: Vec<(PathBuf, Vec<String>)> = d
        .env_files
        .iter()
        .filter(|e| !e.keys.is_empty())
        .map(|e| (e.path.clone(), e.keys.clone()))
        .collect();
    if wanted.is_empty() {
        return Some(Vec::new());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read());
    });
    // Not read (no login here, `bw` busy, an error) or not in time: not compared, and said.
    let Ok(Ok(entries)) = rx.recv_timeout(within) else {
        return None;
    };
    let digest = crate::secrets::add::digest;
    let mut out = Vec::new();
    for (path, keys) in wanted {
        let Ok(text) = std::fs::read_to_string(home.join(&path)) else {
            continue;
        };
        let values = crate::secrets::envfile::values(&text);
        for k in &keys {
            if let (Some(here), Some(there)) = (values.get(k), entries.keys.get(k)) {
                if digest(here.expose()) != digest(there.expose()) && !out.contains(k) {
                    out.push(k.clone());
                }
            }
        }
    }
    Some(out)
}

/// Where [`make_pack`] looks.
struct PackPlaces<'a> {
    cfg: &'a Path,
    home: &'a Path,
    /// Bitwarden's Deploy collection here: a whole-tree move's env keys are checked against it.
    deploy: Option<super::DeployRead>,
    /// The profile folders here (never carried as home folders).
    profiles: &'a [PathBuf],
    /// The biggest pack.
    pack_max: u64,
}

/// Pack the stopped session: refuse a checkout that can't move, keep its work tree in the WIP
/// ref, bundle its commits, and write the pack (conversation, ignored files, crons, hints).
/// With `farm` (rsync over fleet SSH), the files are gathered there as links instead
/// ([`ship::farm`]), within [`ship::RSYNC_MAX`] in all, and the pack holds only the manifest;
/// what keeps them from going that way is a [`ship::Fallback`].
#[allow(clippy::too_many_arguments)]
fn make_pack(
    places: &PackPlaces<'_>,
    rec: &AgentMove,
    machine: &str,
    out: &Path,
    bundle: &Path,
    carried: &Path,
    farm: Option<&Path>,
) -> Result<Packed> {
    let (cfg, home) = (places.cfg, places.home);
    let sid = rec.session_id.as_str();
    let cwd = rec
        .workdir
        .clone()
        .context("the session's folder is not known")?;
    let top = checkout_refusal(&cwd)?;
    // The whole work tree ([`tree`]): gathered first, its untracked secrets left out of the WIP
    // commit.
    let gathered = match rec.tree {
        true => {
            let g = tree::gather(&top)?;
            if let Some(why) = g.refusal() {
                bail!("{why}");
            }
            let read = places
                .deploy
                .clone()
                .context("Bitwarden's Deploy collection can't be read here")?;
            if let Some(why) = tree::deploy_refusal(&top, &g.env_files, &|| read()) {
                bail!("{why}");
            }
            Some(g)
        }
        false => None,
    };
    let unsent = gathered
        .as_ref()
        .map(|g| g.unsent.clone())
        .unwrap_or_default();
    let mut code = git::capture_leaving(&top, &cwd, &rec.id, sid, &unsent)?;
    // The commits go with git ([`super::gitssh`]): pinned for the target to fetch, and only
    // the work in progress in the bundle.
    let git_way = rec.git.as_ref().map(|g| g.way);
    if git_way.is_some() {
        git::pin(&mut code, &rec.id, sid)?;
    }
    // The commits' bundle goes too, a safety net, unless the git remote has the session's
    // commit now: no way to the target may work when the move runs.
    let seen_on_remote = matches!(git_way, Some(GitWay::Fetch | GitWay::Push | GitWay::Remote))
        && gitssh::seen_on_remote(&top, &code.head, code.branch.as_deref());
    let transcript =
        conversation::find(cfg, sid).context("the session's transcript is not on this machine")?;
    let canon_top = top.canonicalize().unwrap_or_else(|_| top.clone());
    let mut written = conversation::written_paths(&transcript, &canon_top);
    if canon_top != top {
        written.extend(conversation::written_paths(&transcript, &top));
        written.sort();
        written.dedup();
    }
    let picked_at = SystemTime::now();
    // The whole work tree's git-ignored files ([`tree`]), else the ignored files the selector
    // picks.
    let (sel, whole, keep) = match gathered {
        Some(g) => {
            let sel = ignored::Selection {
                files: g.files.iter().map(|f| f.path.clone()).collect(),
                skipped: g.left.clone(),
            };
            let whole = tree::Tree {
                files: g.files,
                env_files: g.env_files,
            };
            (sel, Some(whole), Some(g.keep))
        }
        None => {
            let limits = if farm.is_some() {
                ignored::Limits::RSYNC
            } else {
                ignored::Limits::PACK
            };
            (ignored::select_with(&top, &written, limits), None, None)
        }
    };
    let list = Carried {
        at: Some(picked_at),
        files: sel.files.clone(),
        keep,
        unsent,
    };
    crate::fsutil::atomic_write(carried, &serde_json::to_vec(&list)?, 0o600)
        .context("keeping the list of carried files")?;
    let conv = conversation::files(cfg, sid);
    // The ones held out of the main checkout's files at the stop, then any others.
    let mut durable: Vec<(PathBuf, crons::DurableTask)> = rec
        .held_crons
        .iter()
        .map(|h| (h.dir.clone(), h.task.clone()))
        .collect();
    for (p, t) in crons::take_from(&crons::places(&cwd, &top), sid) {
        if !durable.iter().any(|(_, d)| d.id == t.id) {
            durable.push((p, t));
        }
    }
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let durable_top_ids: Vec<String> = if canon(&cwd) == canon(&top) {
        Vec::new()
    } else {
        durable
            .iter()
            .filter(|(p, _)| canon(p) == canon(&top))
            .map(|(_, t)| t.id.clone())
            .collect()
    };
    let session_crons = session_crons_in(&transcript);
    let now: Vec<LiveCron> = session_crons
        .iter()
        .cloned()
        .chain(durable.iter().map(|(_, t)| as_live(t)))
        .collect();
    let snap = rec.snapshot.clone();
    let cancelled_crons = snap
        .as_ref()
        .map(|s| cancelled(&s.crons, &now))
        .unwrap_or_default();
    let state = rec
        .job_id
        .as_deref()
        .and_then(|j| crate::fleet::claude::state::read(cfg, j));
    let color = state
        .as_ref()
        .and_then(|s| s.color.clone())
        .filter(|c| !c.is_empty() && c != "default");
    let name = state
        .and_then(|s| s.name)
        .unwrap_or_else(|| "moved session".into());
    let (pinned, order) = match rec.job_id.as_deref() {
        Some(j) => (
            crate::fleet::claude::pins::read(cfg).iter().any(|p| p == j),
            crate::fleet::claude::state::read_order(cfg, j),
        ),
        None => (false, None),
    };
    let stashes = super::git_out(&top, &["stash", "list"])
        .map(|o| o.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    let flags = rec
        .job_id
        .as_deref()
        .map(|j| launch_flags(cfg, j))
        .unwrap_or_default();
    let mut found = if rec.carry_deps {
        let caps = if farm.is_some() {
            deps::Caps::RSYNC
        } else {
            deps::Caps::PACK
        };
        let mut f = deps_of(cfg, sid, home, &top, &cwd, places.profiles, caps)?;
        let why = format!(
            "it would make the move's pack over its {} limit",
            deps::mib(pack::PACK_MAX)
        );
        for left in &rec.deps_left_out {
            f.drop_folder(left, &why);
        }
        if farm.is_none() && rec.rsync {
            // Meant for rsync, so not fitted before the wind-down: fitted to the pack now.
            fit_pack(&mut f, cfg, sid);
        }
        f.deps.deploy_differs = rec.deps_differs.clone();
        f.deps.deploy_not_compared = rec.deps_not_compared;
        Some(f)
    } else {
        None
    };
    if let Some(farm) = farm {
        let _ = std::fs::remove_dir_all(farm);
        super::create_dirs(farm).map_err(|e| {
            ship::Fallback(format!(
                "making the folder of files to send: {}",
                e.root_cause()
            ))
        })?;
    }
    let bundle_at = farm.map_or_else(|| bundle.to_path_buf(), |f| f.join("code.bundle"));
    let bundled = match seen_on_remote {
        true => git::bundle_wip(&code, &bundle_at)?,
        false => {
            git::bundle(&code, &bundle_at)?;
            true
        }
    };
    let mut manifest = pack::Manifest {
        version: pack::VERSION,
        move_id: rec.id.clone(),
        session_id: sid.to_owned(),
        name,
        // As it was started (`opus[1m]` keeps its context size); else its last answer's.
        model: flags
            .model
            .or_else(|| conversation::last_model(&transcript)),
        effort: flags.effort,
        from_machine: machine.to_owned(),
        old_cwd: cwd.clone(),
        code: Some(code.clone()),
        // The whole work tree's files are listed in `extra.tree` (only a target that takes it
        // gets one).
        ignored: if whole.is_some() {
            Vec::new()
        } else {
            sel.files.clone()
        },
        skipped: sel.skipped.clone(),
        conversation: conv.iter().map(|(_, n)| n.clone()).collect(),
        durable_crons: durable.iter().map(|(_, t)| t.clone()).collect(),
        session_crons,
        // As it was before the wind-down (what it stopped for the move).
        in_flight: match &snap {
            Some(s) => s.in_flight.clone(),
            None => conversation::in_flight(&transcript),
        },
        handover: rec.handover.clone(),
        extra: pack::Extra {
            cancelled_crons,
            durable_top_ids,
            wakeup_pending: snap.as_ref().is_some_and(|s| s.wakeup_pending),
            stashes,
            pinned,
            color,
            order,
            deps: found.as_ref().map(|f| f.deps.clone()),
            sent: None,
            tree: whole,
            git: git_way,
        },
    };
    if let Some(farm) = farm {
        let sent = gather(
            farm,
            &top,
            &sel.files,
            &conv,
            found.as_mut(),
            &mut manifest,
            ship::RSYNC_MAX,
        )?;
        manifest.extra.sent = Some(sent.clone());
        pack::write_manifest(&manifest, out)?;
        let deps_summary = found.as_ref().and_then(|f| f.deps.summary());
        let mut skipped = sel.skipped;
        skipped.truncate(SKIPPED_MAX);
        return Ok(Packed {
            code,
            cron_ids: durable.into_iter().map(|(_, t)| t.id).collect(),
            skipped,
            deps_summary,
            sent: Some(sent),
            homes: found
                .as_ref()
                .map(|f| stale::Carried::of(&f.deps, picked_at)),
            seen_on_remote,
            commits_in_pack: !seen_on_remote,
        });
    }
    // Over the server's limit with home folders in it: the biggest goes, and it is made again.
    let mut commits_in_pack = !seen_on_remote;
    let mut bundled = bundled;
    let written = loop {
        let entries = found.as_ref().map(|f| f.entries.as_slice()).unwrap_or(&[]);
        let w = pack::write_files_within(
            &manifest,
            bundled.then_some(bundle),
            &top,
            &sel.files,
            &conv,
            entries,
            out,
            places.pack_max,
        );
        let over = matches!(&w, Err(e) if e.downcast_ref::<pack::OverCap>().is_some());
        let dropped = over && found.as_mut().is_some_and(|f| f.drop_biggest());
        match found.as_ref() {
            Some(f) if dropped => {
                manifest.extra.deps = Some(f.deps.clone());
            }
            // The commits' bundle, a safety net when they go with git, is what can go next:
            // they come with git alone then (the target asks for the git remote if it must).
            _ if over && git_way.is_some() && commits_in_pack => {
                tracing::info!(move_id = %rec.id, "the commits' bundle does not fit the pack; they go with git alone");
                let _ = std::fs::remove_file(bundle);
                bundled = git::bundle_wip(&code, bundle)?;
                commits_in_pack = false;
            }
            _ => break w,
        }
    };
    let deps_summary = found.as_ref().and_then(|f| f.deps.summary());
    let _ = std::fs::remove_file(bundle);
    written?;
    let mut skipped = sel.skipped;
    skipped.truncate(SKIPPED_MAX);
    Ok(Packed {
        code,
        cron_ids: durable.into_iter().map(|(_, t)| t.id).collect(),
        skipped,
        deps_summary,
        sent: None,
        homes: found
            .as_ref()
            .map(|f| stale::Carried::of(&f.deps, picked_at)),
        seen_on_remote,
        commits_in_pack,
    })
}

/// Gather the files to send with rsync in `farm` (the code bundle is there already): first,
/// within `max` ([`ship::RSYNC_MAX`]) in all, leaving out the biggest home folders `found`
/// carries (said in the manifest's dependencies) until they fit; still over it, a
/// [`ship::Fallback`].
fn gather(
    farm: &Path,
    top: &Path,
    ignored: &[PathBuf],
    conv: &[(PathBuf, PathBuf)],
    mut found: Option<&mut deps::Found>,
    manifest: &mut pack::Manifest,
    max: u64,
) -> Result<pack::Sent> {
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let fixed: u64 = size(&farm.join("code.bundle"))
        + ignored.iter().map(|r| size(&top.join(r))).sum::<u64>()
        + conv.iter().map(|(p, _)| size(p)).sum::<u64>();
    let why = format!("over the {} a move copies with rsync", ship::size_word(max));
    loop {
        let deps: u64 = found
            .as_deref()
            .map_or(0, |f| f.entries.iter().map(|(p, _)| size(p)).sum());
        if fixed + deps <= max {
            break;
        }
        let dropped = match found.as_deref_mut() {
            Some(f) => {
                let d = f.drop_biggest_for(&why);
                manifest.extra.deps = Some(f.deps.clone());
                d
            }
            None => false,
        };
        if !dropped {
            return Err(ship::Fallback(format!(
                "the session's files come to {}, {why}",
                ship::size_word(fixed + deps)
            ))
            .into());
        }
    }
    let entries = found.as_deref().map_or(&[][..], |f| f.entries.as_slice());
    ship::farm(farm, top, ignored, conv, entries).map_err(|e| {
        ship::Fallback(format!("gathering the files to send: {}", e.root_cause())).into()
    })
}

fn step_word(s: MoveStep) -> &'static str {
    match s {
        MoveStep::Requested | MoveStep::WindingDown => "winding down",
        MoveStep::Stopping => "stopping",
        MoveStep::Packing => "packing",
        MoveStep::Uploading => "uploading",
        MoveStep::Uploaded => "uploaded",
        MoveStep::CleaningUp => "cleaning up",
        MoveStep::Done => "done",
        MoveStep::Aborting | MoveStep::Aborted => "aborted",
        MoveStep::Failed => "failed",
        _ => "an unknown step",
    }
}

/// Delete the temporary branch move `id` pushed to the git remote, if it did
/// ([`gitssh::sweep`]): one that can't go now stays for the agent's next start. Whether it is
/// still there.
async fn sweep_branches(ctx: &MoveCtx, id: &str) -> bool {
    let (state, mid) = (ctx.state_dir.clone(), id.to_owned());
    let swept = tokio::task::spawn_blocking(move || gitssh::sweep(&state, &|m| m == mid)).await;
    match swept {
        Ok(s) => s.left.iter().any(|m| m == id),
        Err(e) => {
            tracing::warn!("sweeping a move's temporary branch: {e}");
            true
        }
    }
}

/// The note of a move whose temporary branch on the git remote could not be deleted.
fn branch_left(id: &str) -> String {
    format!(
        "the move's temporary branch {} could not be deleted from the git remote (tried again \
         when the agent starts; delete it by hand if it stays)",
        gitssh::temp_branch(id)
    )
}

/// `MoveGitPush`: the target could not get the session's commits over ssh nor from the git
/// remote: put them on the git remote, in the background ([`gitssh::remote_push`]); the
/// answer goes in the report. Answered already: reported again.
pub fn git_push(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    let rec = ctx.moves.get(id).context("this machine has no such move")?;
    if rec.side != MoveSide::Source {
        bail!("this machine is not the move's source");
    }
    if rec.finished() || rec.git.is_none() || rec.step != MoveStep::Uploaded {
        ctx.report_again();
        bail!(
            "the move is {} here, not waiting for its target's commits",
            step_word(rec.step)
        );
    }
    if rec.git_pushed.is_none() {
        let (c, i) = (ctx.clone(), id.to_owned());
        ctx.spawn(id, async move { git_push_drive(&c, &i).await });
    }
    ctx.report_again();
    Ok(())
}

/// Whether move `id` is over here, or being given up: a push of its temporary branch that ends
/// then sweeps it at once ([`gitssh::push_temp_then`]), as the move's own sweep may have run.
fn move_over(ctx: &MoveCtx, id: &str) -> impl Fn() -> bool + Send + 'static {
    let (moves, id) = (ctx.moves.clone(), id.to_owned());
    move || {
        moves
            .get(&id)
            .is_none_or(|r| r.finished() || r.step == MoveStep::Aborting)
    }
}

async fn git_push_drive(ctx: &MoveCtx, id: &str) {
    let Some(rec) = ctx.moves.get(id) else {
        return;
    };
    let answer = match rec.code.clone().filter(|c| c.top.is_dir()) {
        Some(code) => {
            let (state, mid, over) = (ctx.state_dir.clone(), id.to_owned(), move_over(ctx, id));
            // Not cut off by an abort (a blocking task): it sweeps its branch itself if the move
            // is over when it ends.
            tokio::task::spawn_blocking(move || {
                gitssh::remote_push(
                    &state,
                    &code.top,
                    &code.head,
                    code.branch.as_deref(),
                    &mid,
                    &over,
                )
            })
            .await
            .unwrap_or_else(|e| GitPushed {
                how: GitRemote::Failed,
                note: Some(format!("{e}")),
            })
        }
        None => GitPushed {
            how: GitRemote::Failed,
            note: Some("the session's checkout is gone".into()),
        },
    };
    // Read again: the move may have gone on meanwhile.
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    if rec.finished() {
        return;
    }
    rec.git_pushed = Some(answer);
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
}

/// Drop the move's WIP ref (`refs/pooltime/moving/<session>/<move>`) and the files it made here.
fn drop_leftovers(ctx: &MoveCtx, rec: &AgentMove) {
    let _ = std::fs::remove_file(ctx.file(&rec.id, "pack"));
    let _ = std::fs::remove_file(ctx.file(&rec.id, "bundle"));
    let _ = std::fs::remove_file(ctx.file(&rec.id, CARRIED));
    let _ = std::fs::remove_file(ctx.file(&rec.id, stale::HOMES));
    let _ = std::fs::remove_dir_all(ctx.file(&rec.id, FARM));
    let _ = std::fs::remove_dir_all(ctx.file(&rec.id, SSH_DIR));
    let _ = std::fs::remove_dir_all(ctx.file(&rec.id, GIT_SSH_DIR));
    let Some(cwd) = rec.workdir.as_deref().filter(|c| c.is_dir()) else {
        return;
    };
    let Ok(Some(top)) = checkout_top(cwd) else {
        return;
    };
    let name = format!("refs/pooltime/moving/{}/{}", rec.session_id, rec.id);
    let _ = super::git_out(&top, &["update-ref", "-d", &name]);
}

/// A step failed: start the session again when the move stopped it (unless it runs again
/// already), put back what the move took out, unmark it, say why; and tell the session, when
/// it was told to wind down.
async fn fail(ctx: &MoveCtx, prof: Option<&MoveProfile>, rec: &mut AgentMove, e: anyhow::Error) {
    let stopped = matches!(
        rec.step,
        MoveStep::Stopping | MoveStep::Packing | MoveStep::Uploading
    );
    let running_now = match prof {
        Some(p) if stopped => matches!(p.cli.session_row(&rec.session_id).await, Ok((_, true))),
        _ => false,
    };
    let mut outcome = "the session was left as it was";
    if running_now {
        outcome = "the session runs again here";
    } else if stopped && rec.was_running {
        outcome = "the session could not be started again here; it starts with its next reply";
        if let (Some(p), Some(job)) = (prof, rec.job_id.as_deref()) {
            if p.cli.respawn_job(job).await {
                rec.respawned = true;
                outcome = "the session runs again here";
            }
        }
    } else if stopped {
        outcome = "the session was not running, and is left stopped";
    }
    restore_held_crons(rec);
    drop_leftovers(ctx, rec);
    let branch_kept = sweep_branches(ctx, &rec.id).await;
    let what = step_word(rec.step);
    tracing::warn!(move_id = %rec.id, step = what, error = %format!("{e:#}"), "a move failed");
    // The server sees this one (no paths); the session's own note below says it all.
    rec.error = Some(super::server_note(&format!(
        "{what} failed: {e:#}; {outcome}"
    )));
    rec.step = MoveStep::Failed;
    rec.detail = branch_kept.then(|| branch_left(&rec.id));
    if let Err(e) = ctx.save(rec) {
        tracing::warn!(move_id = %rec.id, "{e:#}");
    }
    if let Some(p) = prof {
        tell_called_off(ctx, p, rec, &format!("{e:#}")).await;
    }
}

/// What a session told to wind down is told when its move is called off; `cleaned`: it was
/// asked to clean its build output first ([`WIND_DOWN_TREE`]), which no abort can undo.
fn called_off_text(to: &str, reason: &str, machine: &str, cleaned: bool) -> String {
    let mut reason: String = reason.trim().chars().take(REASON_MAX).collect();
    if reason.chars().count() == REASON_MAX {
        reason.push('…');
    }
    let rebuild = if cleaned {
        " You were asked to clean your build output before the move, so it may be gone: \
         rebuild what you need."
    } else {
        ""
    };
    format!(
        "[pooltime] The move to {to} was cancelled ({reason}). You are still on {machine} in \
         the same folder.{rebuild} Start again what you stopped and carry on."
    )
}

/// The move is over here without moving the session: when it was told to wind down, tell it
/// (through the usual reply path, which takes the session's lock, and starts it if it is
/// stopped). The record is unmarked already, so the reply goes through.
async fn tell_called_off(ctx: &MoveCtx, prof: &MoveProfile, rec: &AgentMove, reason: &str) {
    if !rec.wind_down_sent {
        return;
    }
    let text = called_off_text(&rec.peer, reason, &ctx.machine, rec.tree);
    if let Err(e) = prof.cli.reply_session(&rec.session_id, &text).await {
        tracing::warn!(move_id = %rec.id, "telling the session its move was called off: {e:#}");
    }
}

/// `MoveFinish`: the target runs the session; clean up here in the background. Done already:
/// reported again.
pub fn finish(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
    let rec = ctx.moves.get(id).context("this machine has no such move")?;
    if rec.side != MoveSide::Source {
        bail!("this machine is not the move's source");
    }
    match rec.step {
        MoveStep::Done => {
            ctx.report_again();
            Ok(())
        }
        MoveStep::Uploaded | MoveStep::CleaningUp => {
            let (c, i) = (ctx.clone(), id.to_owned());
            ctx.spawn(id, async move { finish_drive(&c, &i).await });
            Ok(())
        }
        s => {
            ctx.report_again();
            bail!("the move is {} here, not uploaded", step_word(s))
        }
    }
}

/// What the done source says: what the move left here, if anything.
fn done_note(ctx: &MoveCtx, rec: &AgentMove) -> Option<String> {
    let left = (rec.left_files > 0).then(|| {
        // The server sees this: the folder relative to the agent's (the log has it whole).
        tracing::info!(move_id = %rec.id, folder = %ctx.file(&rec.id, LEFT).display(), "ignored files the move did not carry are kept");
        format!(
            "{} ignored file{} not carried {} kept in this machine's pooltime agent folder, \
             moves/{}.{LEFT}",
            rec.left_files,
            if rec.left_files == 1 { "" } else { "s" },
            if rec.left_files == 1 { "was" } else { "were" },
            rec.id
        )
    });
    let notes: Vec<String> = [left, rec.warning.clone()].into_iter().flatten().collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// The detail of a move whose session came back here before the cleanup ran.
pub const CAME_BACK: &str = "the session came back here";

async fn finish_drive(ctx: &MoveCtx, id: &str) {
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    rec.step = MoveStep::CleaningUp;
    rec.error = None;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
    // The move's temporary branch on the git remote, if the target left it: before the
    // session's worktree goes.
    let branch_kept = sweep_branches(ctx, id).await;
    // A cleanup that fails (a busy background service, a locked file) or keeps something is
    // tried again a few times, waiting longer each time; each try looks again at what it would
    // remove. Then the old copy is kept for the owner to remove by hand.
    let (tries, mut wait) = (ctx.timing.cleanup_tries.max(1), ctx.timing.cleanup_backoff);
    let mut tried = 0;
    let res = loop {
        tried += 1;
        let res = match ctx.profile(rec.profile.as_deref()) {
            Ok(p) => {
                let p = p.clone();
                clean_up(ctx, &p, &mut rec).await
            }
            Err(e) => Err(e),
        };
        let why = match &res {
            Ok(Cleaned::Done | Cleaned::CameBack | Cleaned::Kept(_)) => break res,
            Ok(Cleaned::Retry(why)) => why.clone(),
            Err(e) => format!("{e:#}"),
        };
        if tried >= tries {
            break res;
        }
        tracing::info!(move_id = %id, try_n = tried, "a moved session's cleanup is tried again: {why}");
        rec.detail = Some(super::server_note(&format!(
            "cleaning up here failed (try {tried} of {tries}; trying again in {} s): {why}",
            wait.as_secs()
        )));
        if let Err(e) = ctx.save(&mut rec) {
            tracing::warn!(move_id = %id, "{e:#}");
        }
        tokio::time::sleep(wait).await;
        wait *= 2;
    };
    // The target runs the session (the server finishes a move only then), so it has the home
    // folders the move carried: their old copies here are renamed or marked. Not for a session
    // that came back: a newer move put them back.
    let homes = match res {
        Ok(Cleaned::CameBack) => {
            let _ = std::fs::remove_file(ctx.file(id, stale::HOMES));
            None
        }
        _ => stale::after_move(ctx, &mut rec)
            .await
            .map(|n| super::server_note(&n)),
    };
    // The move's temporary branch on the git remote, if the target left it (swept before the
    // cleanup too, while the checkout was there).
    let branch_kept = branch_kept && sweep_branches(ctx, id).await;
    // Its stand-in may be held off (since it moved, or for the job's removal): it runs elsewhere
    // now, so this machine stands in for it again at once, whether or not the cleanup finished
    // (a retry holds it off again before removing the job). Not when it came back here.
    if !matches!(res, Ok(Cleaned::CameBack)) {
        if let Some(peers) = &ctx.peers {
            peers.unhold(&rec.session_id).await;
        }
    }
    // Done unmarks the session. Given up, its stopped job and folder stay here, the move's ref
    // holding its work: the move is done, but the session stays marked while its job is here (no
    // reply restarts it, and the server keeps the target as its holder) until the owner removes
    // it by hand.
    let given_up = match res {
        Ok(Cleaned::Done) => {
            rec.detail = done_note(ctx, &rec);
            None
        }
        Ok(Cleaned::CameBack) => {
            rec.detail = Some(CAME_BACK.into());
            None
        }
        Ok(Cleaned::Kept(why) | Cleaned::Retry(why)) => Some(why),
        Err(e) => Some(format!(
            "cleaning up failed {tries} time{} ({e:#})",
            if tries == 1 { "" } else { "s" }
        )),
    };
    rec.step = MoveStep::Done;
    rec.error = None;
    if let Some(why) = given_up {
        tracing::warn!(move_id = %id, "a moved session's old copy is kept here: {why}");
        let job = rec.job_id.as_deref().and_then(|j| {
            ctx.profile(rec.profile.as_deref())
                .ok()
                .and_then(|p| crate::fleet::claude::jobfiles::job_path(&p.dir, j))
                .filter(|p| p.is_dir())
                .map(|p| (j.to_owned(), p))
        });
        let how = match &job {
            // `claude rm` keeps a worktree with changes: they go first.
            Some((j, _)) if why.starts_with(CHANGED) => format!(
                "its old folder has changes since the move: commit or clean them, then remove \
                 it by hand (claude rm {j} on {})",
                ctx.machine
            ),
            Some((j, _)) => format!("remove it by hand (claude rm {j} on {})", ctx.machine),
            None => "remove what is left by hand".into(),
        };
        rec.detail = Some(super::server_note(&format!(
            "the session's old copy here is kept: {why}; {how}"
        )));
        rec.kept = job.is_some();
        rec.kept_job = job.map(|(_, p)| p);
    }
    for n in homes
        .into_iter()
        .chain(branch_kept.then(|| branch_left(id)))
    {
        rec.detail = Some(match rec.detail.take() {
            Some(d) => format!("{d}; {n}"),
            None => n,
        });
    }
    let _ = std::fs::remove_file(ctx.file(id, "pack"));
    if rec.step == MoveStep::Done {
        let _ = std::fs::remove_file(ctx.file(id, CARRIED));
    }
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
}

/// Why a cleanup keeps the session's worktree: work there that the move did not carry.
const CHANGED: &str = "the session's worktree changed after the move";

/// How a cleanup ended.
enum Cleaned {
    Done,
    /// The session was moved back here by a newer move: nothing of it is touched.
    CameBack,
    /// The job and its folder stay (why): removing them would lose work, and trying again
    /// changes nothing (the worktree changed after the move, say).
    Kept(String),
    /// The job and its folder stay for now (why); another try may get past it.
    Retry(String),
}

/// Keep the moved work in `refs/pooltime/moved/…`, then remove the moved durable crons and the
/// job with its worktree (`claude rm` removes the worktree Claude Code made for it, unpushed
/// commits included), but only when the moved ref holds everything in that worktree, and once
/// the ignored files the pack did not carry are kept in `<id>.left/`. A session moved back
/// here since is never touched.
async fn clean_up(ctx: &MoveCtx, prof: &MoveProfile, rec: &mut AgentMove) -> Result<Cleaned> {
    if ctx.moves.came_back(&rec.id) {
        return Ok(Cleaned::CameBack);
    }
    let sid = rec.session_id.clone();
    if let Some(job) = rec.job_id.clone() {
        // Past the commit the session belongs to the target: running here as well it is a
        // second copy. It is stopped, and the owner told.
        if let Ok((_, true)) = prof.cli.session_row(&sid).await {
            let key = prof.cli.canonical_id(&sid).await;
            let _turn = lock::wait(&key)
                .await
                .map_err(|_| anyhow::anyhow!("a reply to the session did not finish"))?;
            prof.cli
                .stop(&job)
                .await
                .context("stopping the session, which started again here after the move")?;
            let loud = format!(
                "the session started again on {} after it moved; that copy was stopped (it runs \
                 on {})",
                ctx.machine, rec.peer
            );
            tracing::warn!(move_id = %rec.id, "a moved session ran again on its source; stopped it");
            rec.warning = Some(match rec.warning.take() {
                Some(w) if w.contains(&loud) => w,
                Some(w) => format!("{loud}; {w}"),
                None => loud,
            });
            ctx.save(rec)?;
        }
    }
    let cwd = rec.workdir.clone().filter(|c| c.is_dir());
    // A git error is not "no checkout": the cleanup is tried again.
    let top = match cwd.as_deref() {
        Some(c) => checkout_top(c).context("reading the session's checkout")?,
        None => None,
    };
    let kept_ref = |r: &AgentMove| {
        r.ref_name
            .as_deref()
            .is_some_and(|n| n.starts_with("refs/pooltime/moved/"))
    };
    if !kept_ref(rec) {
        if let (Some(top), Some(code)) = (&top, &rec.code) {
            let mut code = code.clone();
            code.top = top.clone();
            let (t, s) = (top.clone(), sid.clone());
            let name = tokio::task::spawn_blocking(move || git::keep_source(&t, &code, &s))
                .await?
                .context("keeping the moved work in a ref")?;
            rec.ref_name = Some(name);
            ctx.save(rec)?;
        }
    }
    if !kept_ref(rec) {
        return Ok(Cleaned::Kept(
            "the moved work could not be kept in a ref here (its folder is gone)".into(),
        ));
    }
    // Looked at before anything here changes it. `None`: the
    // folder is gone (nothing in it to lose) or is not one Claude Code made (rm leaves it).
    // A whole-tree move's untracked secrets never went in the WIP commit: not a change.
    let unsent = if rec.tree {
        read_carried(&ctx.file(&rec.id, CARRIED))
            .map(|c| c.unsent)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let worktree = match (&top, &rec.code) {
        (Some(top), Some(code)) => match removable_worktree(top, code, &unsent) {
            Removable::Yes(main) => Some(main),
            Removable::NotClaudes => None,
            Removable::Changed(why) => return Ok(Cleaned::Kept(format!("{CHANGED} ({why})"))),
        },
        _ => None,
    };
    // The checkout stays here (a main checkout, or a worktree Claude Code did not make).
    let stays = worktree.is_none() && top.is_some();
    if let (Some(_), Some(top)) = (&worktree, &top) {
        // Another clone or worktree inside it would go too, unpushed work and all. A whole-tree
        // move goes with `git worktree remove --force`, which takes build folders too (its
        // gather passed over checkouts in them and in `.claude/worktrees/`): looked for there.
        // In build output, a clean dependency checkout on its remote goes; one with work stays.
        let (t, whole) = (top.clone(), rec.tree);
        let nested = tokio::task::spawn_blocking(move || {
            if whole {
                tree::cleanup_blockers(&t).len()
            } else {
                ignored::nested_checkouts(&t)
            }
        })
        .await?;
        if nested > 0 {
            return Ok(Cleaned::Kept(format!(
                "the session's worktree holds another checkout ({nested})"
            )));
        }
        // The worktree goes with the job: what the pack did not carry is kept first.
        let (t, list, to) = (
            top.clone(),
            ctx.file(&rec.id, CARRIED),
            ctx.file(&rec.id, LEFT),
        );
        let kept = tokio::task::spawn_blocking(move || keep_left(&t, &list, &to)).await?;
        match kept {
            Ok(n) => {
                if n != rec.left_files {
                    rec.left_files = n;
                    ctx.save(rec)?;
                }
            }
            Err(e) => {
                // A full disk or a file in use may clear: tried again.
                return Ok(Cleaned::Retry(format!(
                    "the ignored files the move did not carry could not be kept ({e:#}); the \
                     session's worktree stays"
                )));
            }
        }
    }
    if rec.tree {
        // The whole work tree moved and was verified there: the worktree goes with git, once
        // it is looked at again as it is now (the job's record goes after, with `claude rm`).
        if let (Some(main), Some(top), Some(code)) = (
            worktree.clone(),
            top.clone().filter(|t| t.is_dir()),
            rec.code.clone(),
        ) {
            if ctx.moves.came_back(&rec.id) {
                return Ok(Cleaned::CameBack);
            }
            let changed = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
                if let Removable::Changed(why) = removable_worktree(&top, &code, &unsent) {
                    return Ok(Some(why));
                }
                let t = top.to_string_lossy().into_owned();
                super::git_out(&main, &["worktree", "remove", "--force", &t])?;
                Ok(None)
            })
            .await?
            .context("removing the session's worktree")?;
            if let Some(why) = changed {
                return Ok(Cleaned::Kept(format!("{CHANGED} ({why})")));
            }
        }
    }
    if let Some(job) = rec.job_id.clone() {
        let here =
            crate::fleet::claude::jobfiles::job_path(&prof.dir, &job).is_some_and(|p| p.is_dir());
        // Looked at again right before: the session may have come back meanwhile.
        if ctx.moves.came_back(&rec.id) {
            return Ok(Cleaned::CameBack);
        }
        if here {
            // The session runs on the target now, and this machine stands in for it: removing
            // its job would also end that stand-in (it claims the same ids), and a stand-in that
            // dies young waits out a backoff, leaving the session unable to message this
            // machine (or `claude rm` fails under it). Stopped and held off first.
            if let Some(peers) = &ctx.peers {
                peers
                    .release_session(
                        &sid,
                        super::target::STANDIN_HOLD,
                        super::target::STANDIN_WAIT,
                    )
                    .await;
            }
            // `claude rm` keeps a worktree with uncommitted changes (an untracked file counts),
            // and the session's moved work is just that. The moved ref holds all of it (checked
            // above, and again here, as time has passed): the worktree is put back to its HEAD
            // first, its ignored files staying.
            if let (Some(_), Some(top), Some(code), false) = (&worktree, &top, &rec.code, rec.tree)
            {
                let (t, c) = (top.clone(), code.clone());
                let cleaned = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
                    if let Removable::Changed(why) = removable_worktree(&t, &c, &[]) {
                        return Ok(Some(why));
                    }
                    if c.wip.is_some() {
                        super::git_out(&t, &["reset", "-q", "--hard", "HEAD"])?;
                        super::git_out(&t, &["clean", "-fdq"])?;
                    }
                    Ok(None)
                })
                .await?
                .context("putting the session's worktree back to its commit")?;
                if let Some(why) = cleaned {
                    return Ok(Cleaned::Kept(format!("{CHANGED} ({why})")));
                }
            }
            prof.cli
                .remove_discarding(&job)
                .await
                .context("removing the session's job")?;
        }
    }
    if let (Some(main), Some(top)) = (worktree, top.clone().filter(|t| t.is_dir())) {
        let t = top.to_string_lossy().into_owned();
        super::git_out(&main, &["worktree", "remove", "--force", &t])
            .context("removing the session's worktree")?;
    }
    // Last: a try again after a failure above still finds the folder as packed.
    if let Some(cwd) = cwd.filter(|c| c.is_dir()) {
        let top = checkout_top(&cwd)
            .ok()
            .flatten()
            .unwrap_or_else(|| cwd.clone());
        for place in crons::places(&cwd, &top) {
            crons::remove_from(&place, &rec.cron_ids).context("removing the moved schedules")?;
        }
    }
    if stays {
        // The checkout stays as the session left it (its moved schedules gone): a move back
        // can return it there.
        if let (Some(top), Some(code)) = (top.filter(|t| t.is_dir()), &rec.code) {
            let carried: Carried = std::fs::read(ctx.file(&rec.id, CARRIED))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            // A whole-tree move's untracked secrets never go in a commit, the home's either: a
            // return home leaves them as they are.
            let leave: Vec<String> = carried
                .unsent
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            let (t, s, l) = (top.clone(), sid.clone(), leave.clone());
            match tokio::task::spawn_blocking(move || git::home_snapshot(&t, &s, &l)).await? {
                Ok((kept, index_tree)) => {
                    let record = home::HomeRecord {
                        profile: rec.profile.clone(),
                        home: git::Home {
                            top,
                            branch: code.branch.clone(),
                            upstream: code.upstream.clone(),
                            head: code.head.clone(),
                            kept,
                            index_tree: Some(index_tree),
                            leave,
                        },
                        carried: carried.files,
                        picked_at: carried.at,
                        left_at: SystemTime::now(),
                    };
                    if let Err(e) = home::put(&ctx.state_dir, &sid, record) {
                        tracing::warn!(move_id = %rec.id, "{e:#}");
                    }
                }
                // No way back there then; the move itself is done.
                Err(e) => {
                    tracing::info!(move_id = %rec.id, "not kept as the session's home: {e:#}")
                }
            }
        }
    }
    Ok(Cleaned::Done)
}

/// The list of what a pack carried (`None`: none written).
fn read_carried(list: &Path) -> Result<Carried> {
    match std::fs::read(list) {
        Ok(b) => serde_json::from_slice(&b).context("reading the list of carried files"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Carried::default()),
        Err(e) => Err(anyhow::Error::from(e).context("reading the list of carried files")),
    }
}

/// Copy the ignored files of the checkout `top` that the pack did not carry (per the list at
/// `list`; none listed: all of them), or that changed after it was made, into `to` (private,
/// files 0600, at their paths); build output is left. A whole-tree move ([`tree`]) keeps what
/// its list says (what was left, secrets and notes in build output too, and folders a
/// `.pooltime/move` line left, whole) and the carried files that changed since, without looking
/// through the checkout again. How many were kept.
fn keep_left(top: &Path, list: &Path, to: &Path) -> Result<usize> {
    let carried = read_carried(list)?;
    let carried_set: std::collections::BTreeSet<&Path> =
        carried.files.iter().map(PathBuf::as_path).collect();
    let changed = |m: Option<SystemTime>| match (carried.at, m) {
        (Some(at), Some(m)) => m > at,
        _ => true,
    };
    let mut n = 0;
    let mut keep_one = |rel: &Path, link: Option<&Path>| -> Result<()> {
        if !super::clean_rel(rel) {
            return Ok(());
        }
        let dest = to.join(rel);
        // Never the folder's name in the error: it may be an ignored one.
        crate::fsutil::create_private_dir(dest.parent().unwrap_or(to))
            .map_err(|e| anyhow::anyhow!("making a folder in {}: {e}", to.display()))?;
        match link {
            Some(target) => {
                let _ = std::fs::remove_file(&dest);
                std::os::unix::fs::symlink(target, &dest)
                    .with_context(|| format!("keeping a link in {}", to.display()))?;
            }
            None => copy_private(&top.join(rel), &dest)
                .with_context(|| format!("keeping a file in {}", to.display()))?,
        }
        n += 1;
        Ok(())
    };
    if let Some(keep) = &carried.keep {
        let mut stack: Vec<PathBuf> = keep.clone();
        stack.extend(
            carried
                .files
                .iter()
                .filter(|f| {
                    let m = std::fs::metadata(top.join(f)).and_then(|m| m.modified());
                    changed(m.ok())
                })
                .cloned(),
        );
        while let Some(rel) = stack.pop() {
            let Ok(m) = std::fs::symlink_metadata(top.join(&rel)) else {
                continue;
            };
            if m.is_dir() {
                let Ok(rd) = std::fs::read_dir(top.join(&rel)) else {
                    continue;
                };
                stack.extend(rd.flatten().map(|e| rel.join(e.file_name())));
            } else if m.is_symlink() {
                let target = std::fs::read_link(top.join(&rel))?;
                keep_one(&rel, Some(&target))?;
            } else if m.is_file() {
                keep_one(&rel, None)?;
            }
        }
        return Ok(n);
    }
    for f in ignored::not_build(top) {
        if f.link.is_none() && carried_set.contains(f.path.as_path()) && !changed(f.modified) {
            continue;
        }
        keep_one(&f.path, f.link.as_deref())?;
    }
    Ok(n)
}

/// Copy `src` to `dest` (0600), through a temporary file beside it renamed over it.
fn copy_private(src: &Path, dest: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let name = dest.file_name().context("a file without a name")?;
    let tmp = dest.with_file_name(format!(".{}.tmp", name.to_string_lossy()));
    let _ = std::fs::remove_file(&tmp);
    let res = (|| -> Result<()> {
        let mut from = std::fs::File::open(src)?;
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        std::io::copy(&mut from, &mut out)?;
        out.sync_all()?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Whether the session's folder may go with its job.
enum Removable {
    /// A worktree Claude Code made, holding nothing the moved ref doesn't; its main checkout.
    Yes(PathBuf),
    /// Not a worktree Claude Code made (the owner's checkout, say): it stays as it is.
    NotClaudes,
    /// A worktree Claude Code made that changed since the move (why).
    Changed(String),
}

/// Whether the folder `top` may go with the session's job: a worktree Claude Code made (under
/// `<main>/.claude/worktrees/`) whose HEAD and work tree are as packed (or its work tree clean,
/// as the cleanup leaves it before `claude rm`).
/// `leave`: untracked files the WIP commit left out (a whole-tree move's secrets), not counted.
fn removable_worktree(top: &Path, code: &git::CodeState, leave: &[PathBuf]) -> Removable {
    let Ok(common) = super::git_out(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ) else {
        return Removable::Changed("git could not read it".into());
    };
    let common = PathBuf::from(common);
    let Some(main) = (match common.file_name() {
        Some(n) if n == ".git" => common.parent().map(Path::to_path_buf),
        _ => None,
    }) else {
        return Removable::NotClaudes;
    };
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let root = canon(&main.join(".claude").join("worktrees"));
    let t = canon(top);
    if !t.starts_with(&root) || t == root {
        return Removable::NotClaudes;
    }
    let same = || -> Result<std::result::Result<(), String>> {
        let head = super::git_out(top, &["rev-parse", "HEAD"])?;
        if head != code.head {
            return Ok(Err("its HEAD moved".into()));
        }
        let want = super::git_out(
            top,
            &[
                "rev-parse",
                &format!("{}^{{tree}}", code.wip.as_deref().unwrap_or(&code.head)),
            ],
        )?;
        // As packed, or put back to its commit by an earlier try (the moved ref holds the rest).
        let now = work_tree(top, leave)?;
        if now != want && now != super::git_out(top, &["rev-parse", "HEAD^{tree}"])? {
            return Ok(Err("its files changed".into()));
        }
        Ok(Ok(()))
    };
    match same() {
        Ok(Ok(())) => Removable::Yes(main),
        Ok(Err(why)) => Removable::Changed(why),
        Err(e) => Removable::Changed(format!("git could not read it: {e:#}")),
    }
}

/// The tree of `top`'s work tree now (tracked and untracked, not-ignored files, less the
/// untracked ones in `leave`), built in a temporary index.
fn work_tree(top: &Path, leave: &[PathBuf]) -> Result<String> {
    let tmp = tempfile::tempdir().context("a temporary folder")?;
    let index = tmp.path().join("index");
    let run = |args: &[&str]| -> Result<String> {
        let out = crate::fleet::git::command()
            .arg("-C")
            .arg(top)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .env("LC_ALL", "C")
            .output()
            .context("running git")?;
        if !out.status.success() {
            bail!(
                "git {}: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    run(&["read-tree", "HEAD"])?;
    run(&["add", "-A"])?;
    for chunk in leave.chunks(100) {
        let mut args = vec![
            "rm".to_owned(),
            "--cached".into(),
            "-q".into(),
            "--ignore-unmatch".into(),
            "--".into(),
        ];
        // As written: a name is not a pattern.
        args.extend(chunk.iter().map(|p| format!(":(literal){}", p.display())));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run(&args)?;
    }
    run(&["write-tree"])
}

/// `MoveAbort` on the source: drop the WIP ref, start the session again when the move stopped
/// it, unmark it. A finished move is reported again.
pub fn abort(ctx: &Arc<MoveCtx>, id: &str, reason: Option<&str>) -> Result<()> {
    let rec = ctx.moves.get(id).context("this machine has no such move")?;
    if rec.finished() {
        ctx.report_again();
        return Ok(());
    }
    if rec.step == MoveStep::CleaningUp {
        // Past the commit: the target owns the session, it never runs here again.
        ctx.report_again();
        bail!("the move is committed; the session is cleaned up here");
    }
    let (c, i) = (ctx.clone(), id.to_owned());
    let reason = reason.map(str::to_owned);
    ctx.replace(
        id,
        async move { abort_drive(&c, &i, reason.as_deref()).await },
    );
    Ok(())
}

async fn abort_drive(ctx: &MoveCtx, id: &str, reason: Option<&str>) {
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    rec.step = MoveStep::Aborting;
    rec.detail = None;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
    {
        // A pack being made when the abort came finishes first, then goes.
        let _packed = ctx.packing.lock().await;
        drop_leftovers(ctx, &rec);
    }
    let branch_kept = sweep_branches(ctx, id).await;
    restore_held_crons(&mut rec);
    if let (true, false, Some(job), Ok(p)) = (
        rec.was_running,
        rec.respawned,
        rec.job_id.clone(),
        ctx.profile(rec.profile.as_deref()),
    ) {
        let running = match p.cli.session_row(&rec.session_id).await {
            Ok((_, r)) => r,
            Err(_) => false,
        };
        if !running {
            rec.respawned = p.cli.respawn_job(&job).await;
            if !rec.respawned {
                rec.detail = Some(
                    "the session could not be started again; it starts with its next reply".into(),
                );
            }
        }
    }
    if branch_kept {
        rec.detail = Some(match rec.detail.take() {
            Some(d) => format!("{d}; {}", branch_left(id)),
            None => branch_left(id),
        });
    }
    rec.step = MoveStep::Aborted;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
    if let Ok(p) = ctx.profile(rec.profile.as_deref()) {
        tell_called_off(ctx, p, &rec, reason.unwrap_or("it was aborted")).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gathering_for_rsync_leaves_out_the_biggest_home_folders_then_falls_back() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let put = |p: &Path, n: usize| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, vec![b'x'; n]).unwrap();
        };
        let top = root.join("top");
        put(&top.join("notes/a.md"), 100);
        put(&root.join("home/.big/x"), 5000);
        put(&root.join("home/.small/y"), 50);
        let farm = root.join("m.out");
        let mut found = deps::Found {
            deps: deps::Deps {
                folders: vec![
                    deps::Folder {
                        path: ".big".into(),
                        files: 1,
                        bytes: 5000,
                    },
                    deps::Folder {
                        path: ".small".into(),
                        files: 1,
                        bytes: 50,
                    },
                ],
                home_files: vec![".big/x".into(), ".small/y".into()],
                ..Default::default()
            },
            entries: vec![
                (root.join("home/.big/x"), "home/.big/x".into()),
                (root.join("home/.small/y"), "home/.small/y".into()),
            ],
        };
        let mut m: pack::Manifest = serde_json::from_value(serde_json::json!({
            "version": 1, "move_id": "m1", "session_id": "s", "name": "n",
            "from_machine": "laptop", "old_cwd": "/Users/me/git/demo",
        }))
        .unwrap();
        std::fs::create_dir(&farm).unwrap();
        let notes = [PathBuf::from("notes/a.md")];
        let sent = gather(&farm, &top, &notes, &[], Some(&mut found), &mut m, 1000).unwrap();
        assert_eq!(
            sent,
            pack::Sent {
                files: 2,
                bytes: 150
            }
        );
        assert!(farm.join("home/.small/y").exists() && !farm.join("home/.big").exists());
        let d = m.extra.deps.clone().unwrap();
        assert_eq!(d.folders.len(), 1);
        assert!(
            d.not_carried
                .iter()
                .any(|n| n.path == "~/.big/" && n.why.contains("a move copies with rsync")),
            "{:?}",
            d.not_carried
        );
        // The checkout's own files alone over the limit: the pack instead.
        let farm2 = root.join("m2.out");
        std::fs::create_dir(&farm2).unwrap();
        let e = gather(&farm2, &top, &notes, &[], None, &mut m, 10).unwrap_err();
        assert!(e.downcast_ref::<ship::Fallback>().is_some(), "{e:#}");
    }

    #[test]
    fn a_deploy_that_cant_be_read_is_not_compared() {
        use crate::secrets::{Entries, Keys, Secret};
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".infra.env"),
            "export A=here\nexport B=same\n",
        )
        .unwrap();
        let d = deps::Deps {
            env_files: vec![deps::EnvNeed {
                path: ".infra.env".into(),
                keys: vec!["A".into(), "B".into()],
            }],
            ..deps::Deps::default()
        };
        let busy: super::super::DeployRead =
            Arc::new(|| Err(crate::secrets::bw::Busy(Duration::ZERO).into()));
        assert_eq!(deploy_differs(&d, tmp.path(), busy, COMPARE_WITHIN), None);
        let slow: super::super::DeployRead = Arc::new(|| {
            std::thread::sleep(Duration::from_secs(2));
            Ok(Entries::default())
        });
        assert_eq!(
            deploy_differs(&d, tmp.path(), slow, Duration::from_millis(50)),
            None
        );
        let read: super::super::DeployRead = Arc::new(|| {
            Ok(Entries {
                keys: Keys::from(std::collections::BTreeMap::from([
                    ("A".to_owned(), Secret::new("there")),
                    ("B".to_owned(), Secret::new(" same ")),
                ])),
                files: Default::default(),
            })
        });
        assert_eq!(
            deploy_differs(&d, tmp.path(), read, COMPARE_WITHIN),
            Some(vec!["A".to_owned()])
        );
    }

    #[test]
    fn launch_flags_are_read_from_respawn_flags() {
        let v = serde_json::json!({"respawnFlags": [
            "--model", "opus[1m]", "--effort", "medium", "--name", "fix the bug"
        ]});
        assert_eq!(
            flags_of(&v),
            LaunchFlags {
                model: Some("opus[1m]".into()),
                effort: Some("medium".into())
            }
        );
        let v = serde_json::json!({"respawnFlags": ["--model=sonnet", "--name", "x"]});
        assert_eq!(
            flags_of(&v),
            LaunchFlags {
                model: Some("sonnet".into()),
                effort: None
            }
        );
        // None, or a flag without its value.
        assert_eq!(flags_of(&serde_json::json!({})), LaunchFlags::default());
        let v = serde_json::json!({"respawnFlags": ["--model", "--effort", "high"]});
        assert_eq!(
            flags_of(&v),
            LaunchFlags {
                model: None,
                effort: Some("high".into())
            }
        );
        // Read from the job's state.json.
        let cfg = tempfile::tempdir().unwrap();
        let job = cfg.path().join("jobs/abcd1234");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            r#"{"respawnFlags":["--model","opus"]}"#,
        )
        .unwrap();
        assert_eq!(
            launch_flags(cfg.path(), "abcd1234").model.as_deref(),
            Some("opus")
        );
        assert_eq!(launch_flags(cfg.path(), "ffff0000"), LaunchFlags::default());
    }

    #[test]
    fn only_an_answer_after_the_wind_down_message_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("t.jsonl");
        let row = |v: serde_json::Value| format!("{v}\n");
        let said = |text: &str| {
            row(
                serde_json::json!({"type": "assistant", "message": {"content": [
                    {"type": "text", "text": text}
                ]}}),
            )
        };
        // An answer to something else, after the mark: not the handover.
        std::fs::write(&t, said("earlier work")).unwrap();
        let mark = std::fs::metadata(&t).unwrap().len();
        let mut body = std::fs::read_to_string(&t).unwrap();
        body.push_str(&said("still on the earlier step"));
        std::fs::write(&t, &body).unwrap();
        assert_eq!(answer_after(&t, mark), None);
        // The message arrives (as blocks), and only what follows it answers.
        body.push_str(&row(
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "text", "text": WIND_DOWN}
            ]}}),
        ));
        std::fs::write(&t, &body).unwrap();
        assert_eq!(answer_after(&t, mark), None, "asked, not answered yet");
        body.push_str(&said("Handover: dev server on :3000"));
        std::fs::write(&t, &body).unwrap();
        assert_eq!(
            answer_after(&t, mark),
            Some(Some("Handover: dev server on :3000".into()))
        );
        // As a plain string too.
        std::fs::write(
            &t,
            row(serde_json::json!({"type": "user", "message": {"content": WIND_DOWN}}))
                + &said("done"),
        )
        .unwrap();
        assert_eq!(answer_after(&t, 0), Some(Some("done".into())));
    }

    #[test]
    fn a_wind_down_queued_mid_turn_counts_as_asked() {
        let queued = |prompt: serde_json::Value| {
            serde_json::json!({"type": "attachment", "attachment": {
                "type": "queued_command", "commandMode": "prompt", "prompt": prompt
            }})
        };
        assert!(is_wind_down(&queued(serde_json::json!(WIND_DOWN))));
        assert!(is_wind_down(&queued(
            serde_json::json!([{"type": "text", "text": WIND_DOWN}])
        )));
        assert!(!is_wind_down(&queued(serde_json::json!("carry on"))));
        // Another kind of attachment holding the text is not the message.
        assert!(!is_wind_down(
            &serde_json::json!({"type": "attachment", "attachment": {
                "type": "edited_text_file", "prompt": WIND_DOWN
            }})
        ));
    }

    #[test]
    fn a_pending_loop_wake_up_is_seen() {
        let cfg = tempfile::tempdir().unwrap();
        let job = cfg.path().join("jobs/abcd1234");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            r#"{"inFlight":{"tasks":1,"kinds":["scheduled_wakeup"]}}"#,
        )
        .unwrap();
        assert!(wakeup_pending(cfg.path(), "abcd1234"));
        std::fs::write(
            job.join("state.json"),
            r#"{"inFlight":{"tasks":1,"kinds":["session_cron"]}}"#,
        )
        .unwrap();
        assert!(!wakeup_pending(cfg.path(), "abcd1234"));
        assert!(!wakeup_pending(cfg.path(), "ffff0000"));
    }

    #[test]
    fn crons_gone_since_the_snapshot_are_the_cancelled_ones() {
        let c = |id: Option<&str>, cron: &str, durable: bool| LiveCron {
            id: id.map(str::to_owned),
            cron: cron.into(),
            prompt: "p".into(),
            recurring: true,
            durable,
        };
        let before = [
            c(Some("a1"), "* * * * *", false),
            c(None, "0 9 * * *", false),
            c(Some("d1"), "0 10 * * *", true),
            c(Some("a2"), "*/5 * * * *", false),
            LiveCron {
                recurring: false,
                ..c(Some("o1"), "30 14 19 12 *", true)
            },
        ];
        let now = [
            c(Some("a2"), "*/5 * * * *", false),
            c(None, "0 9 * * *", false),
        ];
        let gone: Vec<Option<String>> =
            cancelled(&before, &now).into_iter().map(|c| c.id).collect();
        assert_eq!(gone, [Some("a1".to_owned()), Some("d1".to_owned())]);
    }

    #[test]
    fn a_called_off_move_is_explained_briefly() {
        let t = called_off_text(
            "mini-1",
            "uploading failed: the server answered 409",
            "laptop",
            false,
        );
        assert_eq!(
            t,
            "[pooltime] The move to mini-1 was cancelled (uploading failed: the server answered \
             409). You are still on laptop in the same folder. Start again what you stopped and \
             carry on."
        );
        let long = called_off_text("mini-1", &"x".repeat(500), "laptop", false);
        assert!(
            long.contains(&format!("({}…)", "x".repeat(REASON_MAX))),
            "{long}"
        );
        // Asked to clean first: its build output may be gone.
        let cleaned = called_off_text("mini-1", "the target refused", "laptop", true);
        assert!(
            cleaned.contains(
                "in the same folder. You were asked to clean your build output \
                              before the move, so it may be gone: rebuild what you need. Start \
                              again"
            ),
            "{cleaned}"
        );
    }

    #[test]
    fn a_whole_tree_move_asks_the_session_to_clean_with_its_own_tool() {
        assert_eq!(wind_down_text(false), WIND_DOWN);
        let t = wind_down_text(true);
        assert!(t.starts_with(WIND_DOWN_START), "{t}");
        // The clean comes before the handover, which is still asked for.
        let clean = t.find("clean this project's build output").unwrap();
        assert!(clean < t.find("Then reply with a short handover").unwrap());
        for must in [
            "its own build tool's clean command",
            "`cargo clean`",
            "`./gradlew clean`",
            "read what it does, and run it only if it removes build output and nothing else",
            "Never run `git clean -x`",
            "never delete `.env` files, notes, local settings or untracked project files",
            "more than about 2 minutes or needs downloads",
            "skip the cleaning",
        ] {
            assert!(t.contains(must), "{must}: {t}");
        }
        // Scripts that may delete more are not offered as safe.
        for never in ["npm run clean", "make clean"] {
            assert!(!t.contains(never), "{never}: {t}");
        }
        assert!(!WIND_DOWN.contains("clean"), "{WIND_DOWN}");
        // Both read as the wind-down in a transcript.
        assert!(is_wind_down(
            &serde_json::json!({"type": "user", "message": {"content": t}})
        ));
    }

    #[test]
    fn other_unpushed_branches_make_a_warning() {
        assert_eq!(unpushed_warning(&[]), None);
        assert_eq!(
            unpushed_warning(&["stacked".into()]).as_deref(),
            Some("other branches with unpushed commits stay on this machine, not moved: stacked")
        );
        let many: Vec<String> = (1..=7).map(|i| format!("b{i}")).collect();
        assert!(unpushed_warning(&many)
            .unwrap()
            .ends_with("b1, b2, b3, b4, b5 and 2 more"));
    }
}
