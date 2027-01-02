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

use super::conversation::Ids;
use super::jobtmp::JobTmp;
use super::looked::Looked;
use super::record::{HeldCron, Snapshot};
use super::{
    conversation, crons, git, gitssh, home, pack, ship, transfer, tree, AgentMove, MoveCtx,
    MoveProfile,
};
use crate::fleet::claude::activity::{CronTracker, LiveCron};
use crate::fleet::claude::last;
use crate::fleet::claude::lock;
use crate::fleet::claude::rewind::{busy, checkout_top};
use crate::fleet::claude::state::{self, InFlight, JobState};
use crate::fleet::proto::{
    ActivityKind, GitPushed, GitRemote, GitWay, MoveSide, MoveStep, SessionInfo, SessionState,
    SessionStatus,
};

/// What the session is told before it moves: the whole work tree moves ([`super::tree`]), so
/// it is asked first to clean its build output with the project's own tool, so less has to
/// move. Nothing outside it does, so it is asked to bring in what it still needs from there.
pub const WIND_DOWN: &str = "This session is about to move to another machine. Finish or stop \
     the current step. Stop the background shells, dev servers and subagents you started. Leave \
     your schedules and loops (CronCreate, /loop) alone: they move with you. Your whole work tree \
     moves with you, so first, if it is quick and safe, clean this project's build output with \
     its own build tool's clean command, such as `cargo clean`, `./gradlew clean` or `swift \
     package clean`. Before you run any other clean script (an npm script, a make target), read \
     what it does, and run it only if it removes build output and nothing else. Never run `git \
     clean -x`, and never delete `.env` files, notes, local settings or untracked project files. \
     If the clean would take more than about 2 minutes or needs downloads, or you are not sure \
     what is safe to remove, skip the cleaning. Only the work tree and this conversation move. \
     The job's tmp folder is deleted; other files outside the work tree (`/tmp`, your home \
     folder) stay on this machine. Copy files of your own that you still need from there into \
     `.scratch/` at the top of the checkout (create it with a `.gitignore` containing `*`), but \
     never secrets: name those in the handover. Push git clones instead of copying them. Save \
     what must last to git, the issue or PR, or the project's storage. Tools are installed or \
     rebuilt on the new machine. Then reply with a short handover: what was \
     running, and what you need to start again on the new machine to carry on (for example \
     'watch CI run 123 for PR 45', 'dev server on :3000').";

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

/// How often packing looks again at a work tree that changed while it was packed.
const PACK_TRIES: usize = 3;

/// [`crate::fleet::proto::Command::MoveStart`].
#[derive(Clone, Debug)]
pub struct StartCmd {
    pub move_id: String,
    pub session_id: String,
    pub to: String,
    pub force: bool,
    /// Copy the files with rsync over fleet SSH ([`super::ship`]), the pack the fallback.
    pub rsync: bool,
    /// The server asks for the whole work tree ([`super::tree`]); one that doesn't is older,
    /// and the move is refused.
    pub tree: bool,
    /// How the commits go ([`super::gitssh`]); `None` from an older server: refused.
    pub git: Option<crate::fleet::proto::GitPlan>,
}

/// What a move refused for an older pooltime says: the machine (or the fleet server) to update.
pub fn newer_needed(machine: &str) -> String {
    format!("{machine} needs a newer pooltime (update the fleet)")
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
            // Only a server that asks for the whole tree and the commits by git: an older one
            // would have the target take the move the old way.
            let Some(git) = cmd.git.filter(|_| cmd.tree) else {
                bail!("{}", newer_needed("the fleet server"));
            };
            let mut rec = AgentMove::new(&cmd.move_id, &cmd.session_id, MoveSide::Source, &cmd.to);
            rec.profile = Some(profile.to_owned());
            rec.force = cmd.force;
            rec.rsync = cmd.rsync;
            rec.git = Some(git);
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
                if rec.step == MoveStep::Requested {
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
                        tokio::task::spawn_blocking(move || -> Result<Snapshot> {
                            let ids = Ids::of(&cfg, job.as_deref(), &s)?;
                            ids.transcript_or_why(&cfg)?;
                            Ok(snapshot(&cfg, &ids, job.as_deref(), &c, &top))
                        })
                        .await??,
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
                    // A restart that holds the lock may take longer than the lock is waited for.
                    lock::wait_restarts(&key, RESTART_HOLD).await?;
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
                        // A message may have woken it since the move began: a move that fails
                        // starts it again.
                        if !rec.was_running {
                            rec.was_running = true;
                            ctx.save(rec)?;
                        }
                        if let (Some(snap), Some(j)) =
                            (rec.snapshot.as_mut(), rec.job_id.as_deref())
                        {
                            snap.wakeup_pending |= wakeup_pending(&prof.dir, j);
                        }
                        ctx.prompts.let_go(&sid, false);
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
                let (cfg, r) = (prof.dir.clone(), rec.clone());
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
                        deploy,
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
                {
                    // The commits: pushed where they must go, or left for the target to fetch;
                    // the pack's bundle is the safety net.
                    let plan = rec
                        .git
                        .clone()
                        .context("the move's git plan is not known")?;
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
                rec.detail = [how_sent(rec), rec.git_note.clone(), rec.warning.clone()]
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

/// Whether the session should be told to wind down: working, background work, schedules, or files
/// in its job's tmp folder, which the cleanup deletes ([`super::jobtmp`]).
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
    let job = row.job_id.clone();
    tokio::task::spawn_blocking(move || {
        let top = checkout_top(&cwd)
            .ok()
            .flatten()
            .unwrap_or_else(|| cwd.clone());
        // Not known: told, to be sure.
        let Ok(ids) = Ids::of(&cfg, Some(&job), &sid) else {
            return true;
        };
        !live_crons(&cfg, &ids).is_empty()
            || !crons::take_from(&crons::places(&cwd, &top), &ids).is_empty()
            || JobTmp::any(&cfg, &job)
    })
    .await
    .unwrap_or(true)
}

/// The session's live crons per its transcript.
fn live_crons(cfg: &Path, ids: &Ids) -> Vec<LiveCron> {
    let Some(t) = ids.transcript(cfg) else {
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
        let (cfg, s, job) = (prof.dir.clone(), sid.to_owned(), rec.job_id.clone());
        let (now, mark) = tokio::task::spawn_blocking(move || -> Result<(String, u64)> {
            let ids = Ids::of(&cfg, job.as_deref(), &s)?;
            let len = std::fs::metadata(ids.transcript_or_why(&cfg)?)?.len();
            Ok((ids.now, len))
        })
        .await??;
        // Kept before it is sent: a restart right after never sends it twice. (A send that
        // fails costs at most a needless "cancelled" message.)
        rec.wind_down_sent = true;
        rec.wind_down_mark = mark;
        rec.wind_down_in = Some(now);
        rec.wind_down_at = Some(SystemTime::now());
        ctx.save(rec)?;
        prof.cli
            .reply_session(sid, WIND_DOWN)
            .await
            .context("telling the session to wind down")?;
    }
    // An older record's mark is in the conversation under the first id.
    let marked = rec.wind_down_in.clone().unwrap_or_else(|| sid.to_owned());
    let (mark, sent) = (
        rec.wind_down_mark,
        rec.wind_down_at.unwrap_or(rec.updated_at),
    );
    let deadline = tokio::time::Instant::now() + ctx.timing.wind_down;
    let look = async || {
        let (cfg, s, job) = (prof.dir.clone(), sid.to_owned(), rec.job_id.clone());
        let marked = marked.clone();
        tokio::task::spawn_blocking(move || {
            // Read each time: a compaction meanwhile takes it to another transcript, which may
            // begin with a copy of the old one's rows.
            let ids = Ids::of(&cfg, job.as_deref(), &s).ok()?;
            let t = ids.transcript(&cfg)?;
            let mut answer = if ids.now == marked {
                answer_after(&t, mark, None)
            } else {
                answer_after(&t, 0, Some(sent))
            }?;
            // A message that waits for its turn shows nowhere else.
            let last = || last::read(&t).ok().flatten();
            answer.ended = answer.ended && last().is_some_and(|l| !l.over);
            Some(answer)
        })
        .await
        .ok()
        .flatten()
    };
    // Since when nothing but Claude Code's word is missing, and after which answer.
    let mut unsaid: Option<(tokio::time::Instant, Answer)> = None;
    loop {
        tokio::time::sleep(ctx.timing.poll).await;
        let before = unsaid.take();
        if look().await.is_some() {
            if let Ok((row, _)) = prof.cli.session_row(sid).await {
                // These after the listing, so that neither is older than the idle process there.
                let job = state::read(&prof.dir, &row.job_id);
                if let Some(answer) = look().await {
                    if turn_over(&row, job.as_ref(), answer.ended) {
                        return Ok(answer.text);
                    }
                    if only_unsaid(&row, job.as_ref(), answer.ended) {
                        let since = before.filter(|(_, a)| *a == answer).map(|(at, _)| at);
                        let since = since.unwrap_or_else(tokio::time::Instant::now);
                        if since.elapsed() >= ctx.timing.unsaid {
                            tracing::info!(move_id = %rec.id, "the session has been idle since its handover, though Claude Code's file of it doesn't say so");
                            return Ok(answer.text);
                        }
                        unsaid = Some((since, answer));
                    }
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

/// Whether the session, which [`turn_over`] has still at work after its handover, only lacks Claude Code's
/// own word that it isn't. After each turn Claude Code asks the model what to call the session, and only
/// then writes to the job's file that the turn is over. With no answer for 60 s, such as from a pool with
/// nothing left, its process goes idle and the file says `active` until the next turn, and `queued` where a
/// command that ended had begun this one (docs/spikes.md). A message that waits is in its conversation.
/// While a turn, a shell, a subagent or a hook of it runs, that process is not idle. What the file names as
/// running is believed.
fn only_unsaid(row: &SessionInfo, job: Option<&JobState>, ended: bool) -> bool {
    let named = |j: &JobState| {
        j.in_flight.as_ref().is_none_or(InFlight::works) || !j.shells.is_empty() || j.others_run
    };
    ended
        && row.status == Some(SessionStatus::Idle)
        && matches!(row.state, SessionState::Working | SessionState::Blocked)
        && job.is_some_and(|j| j.tempo.is_some() && !named(j))
}

/// Whether the session's turn is over, after its handover, and nothing it started still runs:
/// it is not busy, or its process sits idle and it is only called
/// - `blocked`: Claude Code labels a session so when its last reply reads as waiting on the user,
///   and a handover ("wait for instructions there") often does. A real question or permission
///   prompt shows as waiting, and stays busy;
/// - `working`: Claude Code may go on calling it that after its answer, which [`busy`] believes
///   until its transcript has been quiet for 90 s. Here its answer `ended` the turn and its `job`
///   file says that nothing is left ([`JobState::at_rest`]); short of both, it is waited for.
fn turn_over(row: &SessionInfo, job: Option<&JobState>, ended: bool) -> bool {
    if !busy(row) {
        return true;
    }
    if row.status != Some(SessionStatus::Idle) {
        return false;
    }
    match row.state {
        SessionState::Blocked => {
            let works = |j: &JobState| {
                j.tempo.as_deref() == Some("active")
                    || j.in_flight.as_ref().is_some_and(InFlight::works)
            };
            !job.is_some_and(works)
        }
        SessionState::Working => ended && job.is_some_and(JobState::at_rest),
        _ => false,
    }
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

/// What a session answered to the wind-down message.
#[derive(Debug, PartialEq)]
struct Answer {
    /// Its last text (cut to [`HANDOVER_MAX`] characters), when it has one.
    text: Option<String>,
    /// That text ended the turn (`end_turn`), and nothing was said or done since, nor waits to be.
    ended: bool,
}

/// `Some` once the transcript has, after byte `mark` (and, with `since`, in rows written from
/// then on), the wind-down message as a user row and an answer after it.
fn answer_after(transcript: &Path, mark: u64, since: Option<SystemTime>) -> Option<Answer> {
    let since = since.map(|t| {
        let d = t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
    });
    let mut f = std::fs::File::open(transcript).ok()?;
    f.seek(SeekFrom::Start(mark)).ok()?;
    let mut asked = false;
    let mut answered = false;
    let mut ended = false;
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
        let at = || {
            let t = v.get("timestamp").and_then(|t| t.as_str())?;
            crate::fleet::claude::state::parse_iso_ms(t)
        };
        if since.is_some_and(|s| at().is_none_or(|t| t < s)) {
            continue;
        }
        if is_wind_down(&v) {
            // Only what came after the message answers it.
            asked = true;
            answered = false;
            ended = false;
            last = None;
            continue;
        }
        let kind = v.get("type").and_then(|t| t.as_str());
        if kind == Some("user") {
            // A tool's result, or another message: the turn goes on, or a new one began.
            ended = false;
        }
        if !asked || kind != Some("assistant") {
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
        let stop = v.get("message").and_then(|m| m.get("stop_reason"));
        ended = !text.is_empty() && stop.and_then(|s| s.as_str()) == Some("end_turn");
        if !text.is_empty() {
            last = Some(text.join("\n"));
        }
    }
    let text = last.map(|t| {
        if t.chars().count() > HANDOVER_MAX {
            let mut cut: String = t.chars().take(HANDOVER_MAX - 1).collect();
            cut.push('…');
            cut
        } else {
            t
        }
    });
    answered.then_some(Answer { text, ended })
}

/// The session's live session-only crons per its transcript at `transcript`.
pub(in crate::fleet::agent) fn session_crons_in(transcript: &Path) -> Vec<LiveCron> {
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
pub(in crate::fleet::agent) fn as_live(t: &crons::DurableTask) -> LiveCron {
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
fn snapshot(cfg: &Path, ids: &Ids, job: Option<&str>, cwd: &Path, top: &Path) -> Snapshot {
    let transcript = ids.transcript(cfg);
    let mut crons: Vec<LiveCron> = transcript
        .as_deref()
        .map(session_crons_in)
        .unwrap_or_default();
    crons.extend(
        crons::take_from(&crons::places(cwd, top), ids)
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
    let cfg = &ctx.profile(rec.profile.as_deref())?.dir;
    let ids = Ids::of(cfg, rec.job_id.as_deref(), &rec.session_id)?;
    let held = crons::take_from(&crons::places(&cwd, &top), &ids);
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

/// The extension of what a move's gather left here (`<id>.carried`): read at the cleanup.
const CARRIED: &str = "carried";

/// What the gather of the whole work tree left here ([`tree::Gathered`]).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Carried {
    /// Written by a whole-tree move of this version. A list an older version wrote (or none)
    /// lacks it: what that move left here is not known, so the cleanup keeps the worktree.
    #[serde(default)]
    whole: bool,
    /// The files and folders the target can't get back ([`tree::Gathered::stays`]): while any
    /// is still there, the cleanup keeps the worktree.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stays: Vec<PathBuf>,
    /// The files HEAD does not have (untracked or staged) left out of the WIP commit (secrets).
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
    /// What was gathered to send with rsync (none for a whole pack).
    sent: Option<pack::Sent>,
    /// The commits go with git and `git ls-remote` showed the session's commit on the git
    /// remote: the pack carries only the work in progress, not the commits' bundle.
    seen_on_remote: bool,
    /// The pack (or rsync) carries the commits' bundle.
    commits_in_pack: bool,
}

/// Where [`make_pack`] looks.
struct PackPlaces<'a> {
    cfg: &'a Path,
    /// Bitwarden's Deploy collection here: a whole-tree move's env keys are checked against it.
    deploy: Option<super::DeployRead>,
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
    let cfg = places.cfg;
    let sid = rec.session_id.as_str();
    let cwd = rec
        .workdir
        .clone()
        .context("the session's folder is not known")?;
    let top = checkout_refusal(&cwd)?;
    let read = places
        .deploy
        .clone()
        .context("Bitwarden's Deploy collection can't be read here")?;
    // The whole work tree ([`tree`]): gathered first, its new secrets left out of the WIP
    // commit. A file written between the two (another session's, in a main checkout) was never
    // looked at: both are done again.
    let mut tries = 0;
    let (g, mut code) = loop {
        let g = tree::gather(&top)?;
        if let Some(why) = g.refusal() {
            bail!("{why}");
        }
        if let Some(why) = tree::deploy_refusal(&top, &g.env_files, &|| read()) {
            bail!("{why}");
        }
        let code = git::capture_leaving(&top, &cwd, &rec.id, sid, &g.unsent)?;
        let settled = match &code.wip {
            Some(wip) => g.settled(&top, &code.head, wip)?,
            None => true,
        };
        if settled {
            break (g, code);
        }
        tries += 1;
        if tries == PACK_TRIES {
            bail!("files in the session's checkout kept changing while it was packed");
        }
    };
    // The commits go with git ([`super::gitssh`]): pinned for the target to fetch, and only
    // the work in progress in the bundle.
    let git_way = rec
        .git
        .as_ref()
        .map(|g| g.way)
        .context("the move's git plan is not known")?;
    git::pin(&mut code, &rec.id, sid)?;
    // The commits' bundle goes too, a safety net, unless the git remote has the session's
    // commit now: no way to the target may work when the move runs.
    let seen_on_remote = matches!(git_way, GitWay::Fetch | GitWay::Push | GitWay::Remote)
        && gitssh::seen_on_remote(&top, &code.head, code.branch.as_deref());
    // The conversation it ran when it stopped: it may have changed while it wound down.
    let ids = Ids::of(cfg, rec.job_id.as_deref(), sid)?;
    let transcript = ids.transcript_or_why(cfg)?;
    // The whole work tree's git-ignored files, and what stays here.
    let files: Vec<PathBuf> = g.files.iter().map(|f| f.path.clone()).collect();
    let conv = conversation::files(cfg, &ids);
    let mut left = g.left;
    left.extend(conv.left);
    let left = tree::capped(left);
    let mut looked = g.looked;
    looked.extend(conv.looked);
    let conv = conv.files;
    let whole = tree::Tree {
        files: g.files,
        env_files: g.env_files,
    };
    let list = Carried {
        whole: true,
        stays: g.stays,
        unsent: g.unsent,
    };
    crate::fsutil::atomic_write(carried, &serde_json::to_vec(&list)?, 0o600)
        .context("keeping the list of carried files")?;
    // The ones held out of the main checkout's files at the stop, then any others.
    let mut durable: Vec<(PathBuf, crons::DurableTask)> = rec
        .held_crons
        .iter()
        .map(|h| (h.dir.clone(), h.task.clone()))
        .collect();
    for (p, t) in crons::take_from(&crons::places(&cwd, &top), &ids) {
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
            // Not one of pooltime's own, which is only for the process here.
            (crate::fleet::claude::keep::pinned_by_user(cfg).iter()).any(|p| p == j),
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
        // As it was started (`opus[1m]` keeps its context size); else its last answer's, unless
        // that was on what `fleet_tune` set.
        model: flags
            .model
            .or_else(|| {
                let job = rec.job_id.as_deref()?;
                crate::fleet::claude::tune::own_model(cfg, job)
            })
            .or_else(|| conversation::last_model(&transcript)),
        effort: flags.effort,
        from_machine: machine.to_owned(),
        old_cwd: cwd.clone(),
        code: Some(code.clone()),
        skipped: left.clone(),
        conversation: conv.iter().map(|(_, n)| n.clone()).collect(),
        // As the session's there: it runs under its first id on the target.
        durable_crons: durable
            .iter()
            .map(|(_, t)| crons::DurableTask {
                created_by_session_id: Some(sid.to_owned()),
                ..t.clone()
            })
            .collect(),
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
            sent: None,
            tree: Some(whole),
            git: Some(git_way),
            conversation_id: Some(ids.now.clone()),
            other_ids: ids.others(),
            tune: (rec.job_id.as_deref()).and_then(|j| crate::fleet::claude::tune::carry(cfg, j)),
            deps: None,
        },
    };
    if let Some(farm) = farm {
        let sent = gather(farm, &top, &files, &conv, ship::RSYNC_MAX)?;
        ship::keep_looked(farm, &looked)?;
        manifest.extra.sent = Some(sent.clone());
        pack::write_manifest(&manifest, out)?;
        return Ok(Packed {
            code,
            cron_ids: durable.into_iter().map(|(_, t)| t.id).collect(),
            skipped: left,
            sent: Some(sent),
            seen_on_remote,
            commits_in_pack: !seen_on_remote,
        });
    }
    let mut commits_in_pack = !seen_on_remote;
    let mut bundled = bundled;
    let written = loop {
        let w = pack::write_files_within(
            &manifest,
            bundled.then_some(bundle),
            &top,
            &files,
            &conv,
            out,
            places.pack_max,
        );
        let over = matches!(&w, Err(e) if e.downcast_ref::<pack::OverCap>().is_some());
        match w {
            // The commits' bundle, a safety net when they go with git, is what can go next:
            // they come with git alone then (the target asks for the git remote if it must).
            Err(_) if over && commits_in_pack => {
                tracing::info!(move_id = %rec.id, "the commits' bundle does not fit the pack; they go with git alone");
                let _ = std::fs::remove_file(bundle);
                bundled = git::bundle_wip(&code, bundle)?;
                commits_in_pack = false;
            }
            w => break w,
        }
    };
    let _ = std::fs::remove_file(bundle);
    written?;
    // Written to while they were packed: what went in is not what was looked at.
    if !looked.iter().all(Looked::may_go) {
        let _ = std::fs::remove_file(out);
        bail!("a file of the session's changed into one that holds a secret while it was packed");
    }
    Ok(Packed {
        code,
        cron_ids: durable.into_iter().map(|(_, t)| t.id).collect(),
        skipped: left,
        sent: None,
        seen_on_remote,
        commits_in_pack,
    })
}

/// Gather the files to send with rsync in `farm` (the code bundle is there already), within
/// `max` ([`ship::RSYNC_MAX`]) in all; over it, a [`ship::Fallback`].
fn gather(
    farm: &Path,
    top: &Path,
    ignored: &[PathBuf],
    conv: &[(PathBuf, PathBuf)],
    max: u64,
) -> Result<pack::Sent> {
    let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
    let total: u64 = size(&farm.join("code.bundle"))
        + ignored.iter().map(|r| size(&top.join(r))).sum::<u64>()
        + conv.iter().map(|(p, _)| size(p)).sum::<u64>();
    if total > max {
        return Err(ship::Fallback(format!(
            "the session's files come to {}, over the {} a move copies with rsync",
            ship::size_word(total),
            ship::size_word(max)
        ))
        .into());
    }
    ship::farm(farm, top, ignored, conv).map_err(|e| {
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

/// How [`called_off_text`] ends: its reason can have lines.
pub const CALLED_OFF_ENDS: &str = "Start again what you stopped and carry on.";

/// What a session told to wind down is told when its move is called off: it was asked to
/// clean its build output first ([`WIND_DOWN`]), which no abort can undo.
fn called_off_text(to: &str, reason: &str, machine: &str) -> String {
    let mut reason: String = reason.trim().chars().take(REASON_MAX).collect();
    if reason.chars().count() == REASON_MAX {
        reason.push('…');
    }
    format!(
        "[pooltime] The move to {to} was cancelled ({reason}). You are still on {machine} in \
         the same folder. You were asked to clean your build output before the move, so it may \
         be gone: rebuild what you need. Start again what you stopped and carry on."
    )
}

/// The move is over here without moving the session: when it was told to wind down, tell it
/// (through the usual reply path, which takes the session's lock, and starts it if it is
/// stopped). The record is unmarked already, so the reply goes through.
async fn tell_called_off(ctx: &MoveCtx, prof: &MoveProfile, rec: &AgentMove, reason: &str) {
    if !rec.wind_down_sent {
        return;
    }
    let text = called_off_text(&rec.peer, reason, &ctx.machine);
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
fn done_note(rec: &AgentMove) -> Option<String> {
    rec.warning.clone()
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
    // A cleanup that fails (a busy background service, a locked file) is tried again a few
    // times, waiting longer each time; each try looks again at what it would remove. Then the
    // old copy is kept for the owner to remove by hand.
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
            Ok(_) => break res,
            Err(e) => format!("{e:#}"),
        };
        if tried >= tries {
            break res;
        }
        tracing::info!(move_id = %id, try_n = tried, "a moved session's cleanup is tried again: {why}");
        rec.detail = Some(super::server_note(&format!(
            "cleaning up on {} failed (try {tried} of {tries}; trying again in {} s): {why}",
            ctx.machine,
            wait.as_secs()
        )));
        if let Err(e) = ctx.save(&mut rec) {
            tracing::warn!(move_id = %id, "{e:#}");
        }
        tokio::time::sleep(wait).await;
        wait *= 2;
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
            rec.detail = done_note(&rec);
            None
        }
        Ok(Cleaned::FolderStays(note)) => {
            tracing::info!(move_id = %id, "{note}");
            let notes: Vec<String> = [done_note(&rec), Some(super::server_note(&note))]
                .into_iter()
                .flatten()
                .collect();
            rec.detail = Some(notes.join("; "));
            None
        }
        Ok(Cleaned::CameBack) => {
            rec.detail = Some(CAME_BACK.into());
            None
        }
        Ok(Cleaned::Kept(why)) => Some(why),
        Err(e) => Some(gave_up(&e, tries)),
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
        let how = match (&job, &rec.folder_stays) {
            // Its folder is locked, and no longer the job's: it outlives `claude rm`.
            (Some((j, _)), Some(note)) => format!(
                "remove it by hand (claude rm {j} on {}); {note}",
                ctx.machine
            ),
            // `claude rm` deletes a worktree with every git-ignored file in it.
            (Some((j, _)), None) if rec.workdir.as_deref().is_some_and(in_claudes_worktree) => {
                format!(
                    "keep what you need of its worktree, which goes too, then remove it by hand \
                     (claude rm {j} on {})",
                    ctx.machine
                )
            }
            (Some((j, _)), None) => {
                format!("remove it by hand (claude rm {j} on {})", ctx.machine)
            }
            (None, Some(note)) => note.clone(),
            (None, None) => "remove what is left by hand".into(),
        };
        rec.detail = Some(super::server_note(&format!(
            "old copy kept on {}: {why}; {how}",
            ctx.machine
        )));
        rec.kept = job.is_some();
        rec.kept_job = job.map(|(_, p)| p);
    }
    if branch_kept {
        let n = branch_left(id);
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

/// Why a cleanup gave up after `tries`: what went wrong first (a row cuts the end off), then
/// what it was doing.
fn gave_up(e: &anyhow::Error, tries: u32) -> String {
    let mut doing: Vec<String> = e.chain().map(ToString::to_string).collect();
    let cause = doing.pop().unwrap_or_default();
    let times = match tries {
        1 => "tried once".to_owned(),
        n => format!("tried {n} times"),
    };
    doing.push(times);
    format!("{cause} ({})", doing.join(", "))
}

/// Why the session's worktree stays here when its job goes: removing it would lose something.
enum Stays {
    /// Work there that the move did not carry (what changed).
    Changed(String),
    /// Another clone or worktree inside it (how many).
    Nested(usize),
    /// Files the move left here, which the target can't get back ([`tree::Gathered::stays`]);
    /// `staged`: only the index has one of them.
    Files { count: usize, staged: bool },
    /// An older pooltime made the move, and what it left here is not listed
    /// ([`Carried::whole`]).
    Older,
}

impl Stays {
    /// The worktree is as the session left it, and what may not go in a commit is known: a move
    /// back can return the session there.
    fn as_left(&self) -> bool {
        matches!(self, Stays::Nested(_) | Stays::Files { .. })
    }

    /// What the move's row says: why, and how to remove the folder `rel` (relative to the
    /// repo's main checkout) by hand.
    fn note(&self, rel: &Path, machine: &str) -> String {
        let why = match self {
            Stays::Changed(why) => format!("it changed after the move ({why})"),
            Stays::Nested(n) => format!("it holds another checkout ({n})"),
            Stays::Files { count, staged } => format!(
                "it holds files the move did not carry ({count}: secrets, notes in build output, \
                 or what .pooltime/move leaves){}",
                match staged {
                    true =>
                        ", one of them only staged, where ls doesn't show it (git diff --cached \
                         --name-only does)",
                    false => "",
                }
            ),
            Stays::Older => {
                "an older pooltime made the move, so what it left there is not known".to_owned()
            }
        };
        format!(
            "the session's old worktree stays on {machine}: {why}; keep what you need of it, then \
             remove it in the repo there (git worktree remove -f -f {})",
            rel.display()
        )
    }
}

/// How a cleanup ended.
enum Cleaned {
    Done,
    /// The session was moved back here by a newer move: nothing of it is touched.
    CameBack,
    /// The job is gone, the session's worktree stays, locked (the note for the owner).
    FolderStays(String),
    /// The job and its folder stay (why): removing them would lose work, and trying again
    /// changes nothing.
    Kept(String),
}

/// Keep the moved work in `refs/pooltime/moved/…`, then remove the worktree Claude Code made
/// for the session with `git worktree remove`, but only when the moved ref holds everything in
/// it and nothing the move left here would go with it (else it stays, locked: [`Stays`]); then
/// its job with `claude rm` and the moved durable crons. A session moved back here since is
/// never touched.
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
            "the moved work could not be kept in a ref (its folder is gone)".into(),
        ));
    }
    // Looked at before anything here changes it. `None`: the folder is gone (nothing in it to
    // lose) or is not one Claude Code made (it stays). The untracked secrets never went in the
    // WIP commit: not a change.
    let carried = read_carried(&ctx.file(&rec.id, CARRIED))?;
    // Only its index has one of the secrets left here: a return home would write over that.
    let index_only = carried.stays.iter().any(|p| p == Path::new(".git"));
    if index_only {
        home::remove(&ctx.state_dir, &sid)?;
    }
    let mut left: Option<Stays> = None;
    let worktree = match (&top, &rec.code) {
        (Some(top), Some(code)) => match removable_worktree(top, code, &carried.unsent) {
            Removable::Yes(main) => Some(main),
            Removable::NotClaudes => None,
            Removable::Changed(why) => {
                left = Some(Stays::Changed(why));
                None
            }
        },
        _ => None,
    };
    // The checkout stays here (a main checkout, or a worktree Claude Code did not make).
    let not_claudes = worktree.is_none() && left.is_none() && top.is_some();
    if let (Some(main), Some(top), Some(code)) = (
        worktree.clone(),
        top.clone().filter(|t| t.is_dir()),
        rec.code.clone(),
    ) {
        // Another clone or worktree inside it would go too, unpushed work and all, as would
        // what the move left here and the target can't get back: the worktree is kept then.
        // `git worktree remove --force` takes build folders too (the gather passed over
        // checkouts in them and in `.claude/worktrees/`): looked for there. In build output, a
        // clean dependency checkout on its remote goes; one with work stays.
        let (t, kept) = (top.clone(), carried.stays.clone());
        let (nested, files) = tokio::task::spawn_blocking(move || {
            let files = kept
                .iter()
                .filter(|r| super::clean_rel(r) && std::fs::symlink_metadata(t.join(r)).is_ok())
                .count();
            (tree::cleanup_blockers(&t).len(), files)
        })
        .await?;
        if !carried.whole {
            // What an older version left here (it kept those aside itself) is not known, and
            // would go with the worktree.
            left = Some(Stays::Older);
        } else if nested > 0 {
            left = Some(Stays::Nested(nested));
        } else if files > 0 {
            left = Some(Stays::Files {
                count: files,
                staged: index_only,
            });
        } else {
            // The whole work tree moved and was verified there: the worktree goes with git,
            // once it is looked at again as it is now (the job's record goes after, with
            // `claude rm`).
            if ctx.moves.came_back(&rec.id) {
                return Ok(Cleaned::CameBack);
            }
            let unsent = carried.unsent.clone();
            left = tokio::task::spawn_blocking(move || -> Result<Option<Stays>> {
                if let Removable::Changed(why) = removable_worktree(&top, &code, &unsent) {
                    return Ok(Some(Stays::Changed(why)));
                }
                // The lock Claude Code left for the stopped session, or that of an earlier move
                // away, had the return not let go of it.
                git::unlock_to_remove(&top)?;
                let t = top.to_string_lossy().into_owned();
                super::git_out(&main, &["worktree", "remove", "--force", &t])?;
                Ok(None)
            })
            .await?
            .context("removing the session's worktree")?;
        }
    }
    // Locked before the job goes: neither `claude rm` nor a cleanup (Claude Code's, pooltime's)
    // deletes it then.
    if let (Some(l), Some(top)) = (&left, top.clone()) {
        if ctx.moves.came_back(&rec.id) {
            return Ok(Cleaned::CameBack);
        }
        let rel = tokio::task::spawn_blocking(move || {
            git::lock_left(&top)?;
            anyhow::Ok(under_main(&top))
        })
        .await?
        .context("keeping the session's worktree")?;
        rec.folder_stays = Some(l.note(&rel, &ctx.machine));
        ctx.save(rec)?;
    } else {
        // An earlier try found something to keep that is gone now.
        rec.folder_stays = None;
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
            // The job's record only: its worktree went above, or stays here. `claude rm` would
            // delete one that stays with its ignored files (or, locked, refuse the job): the
            // job lets go of it first.
            if left.is_some() {
                crate::fleet::claude::jobfiles::forget_worktree(&prof.dir, &job)
                    .context("keeping the session's worktree when its job goes")?;
            }
            prof.cli
                .remove_discarding(&job)
                .await
                .context("removing the session's job")?;
        }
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
    if !index_only && (not_claudes || left.as_ref().is_some_and(Stays::as_left)) {
        // The checkout stays as the session left it (its moved schedules gone): a move back
        // can return it there.
        if let (Some(top), Some(code)) = (top.filter(|t| t.is_dir()), &rec.code) {
            // The untracked secrets never go in a commit, the home's either: a return home
            // leaves them as they are.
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
    Ok(match rec.folder_stays.clone() {
        Some(n) => Cleaned::FolderStays(n),
        None => Cleaned::Done,
    })
}

/// The linked worktree `top` as said in its repo's main checkout: `.claude/worktrees/<name>`.
fn under_main(top: &Path) -> PathBuf {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let t = canon(top);
    let common = super::git_out(
        top,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    common
        .ok()
        .and_then(|c| Path::new(&c).parent().map(canon))
        .and_then(|main| t.strip_prefix(&main).ok().map(Path::to_path_buf))
        .unwrap_or(t)
}

/// Whether `dir`, still here, is in a worktree Claude Code makes for a session, by its path.
fn in_claudes_worktree(dir: &Path) -> bool {
    let parts: Vec<_> = dir.components().map(|c| c.as_os_str()).collect();
    dir.is_dir() && parts.windows(2).any(|w| w == [".claude", "worktrees"])
}

/// What the gather left here, as [`make_pack`] wrote it (none written: nothing).
fn read_carried(list: &Path) -> Result<Carried> {
    match std::fs::read(list) {
        Ok(b) => serde_json::from_slice(&b).context("reading the list of carried files"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Carried::default()),
        Err(e) => Err(anyhow::Error::from(e).context("reading the list of carried files")),
    }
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
    fn gathering_for_rsync_falls_back_over_its_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().join("top");
        std::fs::create_dir_all(top.join("notes")).unwrap();
        std::fs::write(top.join("notes/a.md"), [b'x'; 100]).unwrap();
        let farm = tmp.path().join("m.out");
        std::fs::create_dir(&farm).unwrap();
        let notes = [PathBuf::from("notes/a.md")];
        let e = gather(&farm, &top, &notes, &[], 99).unwrap_err();
        assert!(e.downcast_ref::<ship::Fallback>().is_some(), "{e:#}");
        let sent = gather(&farm, &top, &notes, &[], 100).unwrap();
        assert_eq!(
            sent,
            pack::Sent {
                files: 1,
                bytes: 100
            }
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
        let text = |mark| answer_after(&t, mark, None).map(|a| a.text);
        assert_eq!(text(mark), None);
        // The message arrives (as blocks), and only what follows it answers.
        body.push_str(&row(
            serde_json::json!({"type": "user", "message": {"content": [
                {"type": "text", "text": WIND_DOWN}
            ]}}),
        ));
        std::fs::write(&t, &body).unwrap();
        assert_eq!(text(mark), None, "asked, not answered yet");
        body.push_str(&said("Handover: dev server on :3000"));
        std::fs::write(&t, &body).unwrap();
        assert_eq!(
            text(mark),
            Some(Some("Handover: dev server on :3000".into()))
        );
        // As a plain string too.
        std::fs::write(
            &t,
            row(serde_json::json!({"type": "user", "message": {"content": WIND_DOWN}}))
                + &said("done"),
        )
        .unwrap();
        assert_eq!(text(0), Some(Some("done".into())));
    }

    #[test]
    fn an_answer_has_ended_only_with_its_last_text() {
        let tmp = tempfile::tempdir().unwrap();
        let t = tmp.path().join("t.jsonl");
        let user =
            |c: serde_json::Value| serde_json::json!({"type": "user", "message": {"content": c}});
        let said = |stop: serde_json::Value, block: serde_json::Value| serde_json::json!({"type": "assistant", "message": {"stop_reason": stop, "content": [block]}});
        let words = || serde_json::json!({"type": "text", "text": "Handover: nothing"});
        let asked = || user(WIND_DOWN.into());
        let end = || said("end_turn".into(), words());
        let call = || {
            let tool =
                serde_json::json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {}});
            said("tool_use".into(), tool)
        };
        let result = || user(serde_json::json!([{"type": "tool_result", "tool_use_id": "t1"}]));
        let other = |kind: &str| serde_json::json!({"type": kind, "subtype": "turn_duration"});
        let side = || {
            let mut v = call();
            v["isSidechain"] = true.into();
            v
        };
        let cases = [
            ("its handover", vec![asked(), end()], true),
            (
                "after its tools",
                vec![asked(), call(), result(), end()],
                true,
            ),
            (
                "rows of no message since",
                vec![asked(), end(), other("system"), side()],
                true,
            ),
            (
                "words before a tool",
                vec![asked(), said("tool_use".into(), words()), call()],
                false,
            ),
            ("a tool that runs", vec![asked(), end(), call()], false),
            ("a tool's result", vec![asked(), call(), result()], false),
            (
                "a message since",
                vec![asked(), end(), user("one more".into())],
                false,
            ),
            ("asked again", vec![asked(), end(), asked(), call()], false),
            (
                "cut short",
                vec![asked(), said("max_tokens".into(), words())],
                false,
            ),
            (
                "no reason given",
                vec![asked(), said(().into(), words())],
                false,
            ),
            (
                "no words",
                vec![
                    asked(),
                    said("end_turn".into(), serde_json::json!({"type": "thinking"})),
                ],
                false,
            ),
        ];
        for (what, rows, ended) in cases {
            let body: String = rows.iter().map(|r| format!("{r}\n")).collect();
            std::fs::write(&t, body).unwrap();
            assert_eq!(answer_after(&t, 0, None).unwrap().ended, ended, "{what}");
        }
    }

    #[test]
    fn a_turn_is_over_only_when_all_says_so() {
        use serde_json::{json, Value};
        let cfg = tempfile::tempdir().unwrap();
        let sid = "abcd1234-1111-4222-8333-444455556666";
        // Written just now, as after any answer: for 90 s its activity is still "working".
        let transcript = cfg.path().join("t.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let file = cfg.path().join("jobs/abcd1234/state.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Of a session listed as `state` and `status`, its job file at rest but for `at`.
        let over = |state: &str, status: &str, at: &str, v: Value, ended: bool| {
            let mut job = json!({"sessionId": sid, "state": state, "linkScanPath": transcript,
                "tempo": "idle", "fan": [], "inFlight":
                    {"tasks": 0, "queued": 0, "kinds": [], "drainableMonitors": 0}});
            if !at.is_empty() {
                *job.pointer_mut(at).unwrap() = v;
            }
            std::fs::write(&file, job.to_string()).unwrap();
            let listed = json!([{"id": "abcd1234", "sessionId": sid, "kind": "background",
                "cwd": "/", "state": state, "status": status, "pid": 4242}]);
            let rows = crate::fleet::claude::list::parse_agents(&listed.to_string(), cfg.path());
            let job = state::read(cfg.path(), "abcd1234");
            turn_over(&rows.unwrap()[0], job.as_ref(), ended)
        };
        let none = || Value::Null;
        for state in ["working", "blocked", "done"] {
            assert!(over(state, "idle", "", none(), true), "{state}");
        }
        let runs = |kind: &str| json!({"tasks": 1, "queued": 0, "kinds": [kind]});
        let shell = json!([{"kind": "shell", "id": "b1", "label": "sleep 9", "startedAt": 1}]);
        let agent = json!([{"kind": "agent", "id": "a1"}]);
        let cases = [
            ("a shell", "working", "/inFlight", runs("local_bash")),
            ("a subagent", "working", "/inFlight", runs("local_agent")),
            ("an MCP task", "working", "/inFlight", runs("mcp_task")),
            ("an unknown kind", "working", "/inFlight", runs("teleport")),
            ("a bare count", "working", "/inFlight/tasks", json!(1)),
            (
                "a monitor",
                "working",
                "/inFlight/drainableMonitors",
                json!(1),
            ),
            ("a shell only `fan` has", "working", "/fan", shell),
            ("a subagent only `fan` has", "working", "/fan", agent),
            // A shell or subagent that just ended wakes the session.
            ("a queued message", "working", "/inFlight/queued", json!(1)),
            ("a turn", "working", "/tempo", json!("active")),
            // What this build can't read is no proof that nothing runs.
            ("no word of what runs", "working", "/inFlight", none()),
            ("no tempo", "working", "/tempo", none()),
            (
                "a shell, blocked",
                "blocked",
                "/inFlight",
                runs("local_bash"),
            ),
            ("a turn, blocked", "blocked", "/tempo", json!("active")),
            (
                "a subagent, blocked",
                "blocked",
                "/inFlight",
                runs("local_agent"),
            ),
            ("a shell, done", "done", "/inFlight", runs("local_bash")),
        ];
        for (what, state, at, v) in cases {
            assert!(!over(state, "idle", at, v, true), "{what}");
        }
        // All but the status looks over while a Stop hook runs, which may send the session on.
        for status in ["busy", "waiting", "shell"] {
            assert!(!over("working", status, "", none(), true), "{status}");
            assert!(!over("blocked", status, "", none(), true), "{status}");
        }
        assert!(
            !over("working", "idle", "", none(), false),
            "no handover yet"
        );
        // Wake-ups move with the session: they are no work.
        for state in ["working", "blocked"] {
            assert!(
                over(state, "idle", "/inFlight", runs("session_cron"), true),
                "{state}"
            );
        }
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
        );
        // Asked to clean first: its build output may be gone.
        assert_eq!(
            t,
            "[pooltime] The move to mini-1 was cancelled (uploading failed: the server answered \
             409). You are still on laptop in the same folder. You were asked to clean your \
             build output before the move, so it may be gone: rebuild what you need. Start \
             again what you stopped and carry on."
        );
        let long = called_off_text("mini-1", &"x".repeat(500), "laptop");
        assert!(
            long.contains(&format!("({}…)", "x".repeat(REASON_MAX))),
            "{long}"
        );
    }

    #[test]
    fn a_move_asks_the_session_to_clean_with_its_own_tool() {
        let t = WIND_DOWN;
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
            // Nothing outside the work tree comes: what it needs from there it brings in.
            "The job's tmp folder is deleted; other files outside the work tree (`/tmp`, your home folder) stay on this machine",
            "into `.scratch/` at the top of the checkout (create it with a `.gitignore` containing `*`), but never secrets",
            "Push git clones instead of copying them",
            "are installed or rebuilt on the new machine",
        ] {
            assert!(t.contains(must), "{must}: {t}");
        }
        // Scripts that may delete more are not offered as safe.
        for never in ["npm run clean", "make clean"] {
            assert!(!t.contains(never), "{never}: {t}");
        }
        // It reads as the wind-down in a transcript.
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

    /// Both ways a move sends files, rsync's list and the pack, hold no secret: not a staged
    /// env file, an untracked key, a git-ignored one, nor one in the conversation.
    #[test]
    fn neither_rsyncs_files_nor_the_pack_nor_the_commit_holds_a_secret() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (top, cfg) = (root.join("app"), root.join("cfg"));
        let put = |p: PathBuf, body: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        let git = |args: &[&str]| {
            let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
            let o = crate::fleet::git::git(&top, &[&id[..], args].concat()).unwrap();
            assert!(
                o.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            String::from_utf8_lossy(&o.stdout).into_owned()
        };
        put(top.join(".gitignore"), "notes/\n.env\n");
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "one"]);
        let marker = "VALUE-FAKE-1234567";
        put(top.join(".env"), &format!("API_TOKEN={marker}\n"));
        git(&["add", "-f", ".env"]);
        put(top.join("notes/plan.md"), "the plan\n");
        put(
            top.join("notes/conf.json"),
            &format!("{{\"db_password\": \"{marker}\"}}"),
        );
        put(top.join("lib/new.rs"), "fn new() {}\n");
        put(top.join("lib/notes/deep.md"), "in an untracked folder\n");
        put(
            top.join("lib/release.properties"),
            &format!("storePassword={marker}\n"),
        );
        let sid = "8e1b4946-9a00-4707-9744-fc42659b67c7";
        put(cfg.join(format!("projects/-app/{sid}.jsonl")), "{}\n");
        put(
            cfg.join(format!("file-history/{sid}/a@v1")),
            &format!("API_TOKEN={marker}\n"),
        );
        put(
            cfg.join(format!("file-history/{sid}/b@v1")),
            "fn main() {}\n",
        );
        put(
            cfg.join(format!("session-env/{sid}/hook.sh")),
            &format!("export T={marker}\n"),
        );
        let deploy: super::super::DeployRead = std::sync::Arc::new(move || {
            Ok(crate::secrets::Entries {
                keys: crate::secrets::Keys::from(std::collections::BTreeMap::from([(
                    "API_TOKEN".to_owned(),
                    crate::secrets::Secret::new(marker),
                )])),
                files: Default::default(),
            })
        });
        let places = PackPlaces {
            cfg: &cfg,
            deploy: Some(deploy),
            pack_max: 1 << 30,
        };
        let mut rec = AgentMove::new("m0123456789abcdef", sid, MoveSide::Source, "mini-1");
        rec.workdir = Some(top.clone());
        rec.git = Some(serde_json::from_value(serde_json::json!({"way": "bundle"})).unwrap());
        let at = |n: &str| root.join(n);
        let make = |farm: Option<&Path>| {
            let (out, bundle, carried) = (at("m.pack"), at("m.bundle"), at("m.carried"));
            make_pack(&places, &rec, "laptop", &out, &bundle, &carried, farm).unwrap()
        };
        let want = [
            "conversation/file-history/8e1b4946-9a00-4707-9744-fc42659b67c7/b@v1",
            "conversation/projects/8e1b4946-9a00-4707-9744-fc42659b67c7.jsonl",
            "ignored/lib/notes/deep.md",
            "ignored/notes/plan.md",
        ];
        // rsync's list, as it is given to it.
        let farm = at("m.out");
        let packed = make(Some(&farm));
        let list = std::fs::read(farm.join(ship::LIST)).unwrap();
        let mut sent: Vec<&str> = list
            .split(|b| *b == 0)
            .filter(|n| !n.is_empty())
            .map(|n| std::str::from_utf8(n).unwrap())
            .filter(|n| *n != "code.bundle")
            .collect();
        sent.sort_unstable();
        assert_eq!(sent, want);
        // The pack.
        make(None);
        let into = at("unpacked");
        let m = pack::read(&at("m.pack"), &into).unwrap();
        for name in &want {
            assert!(into.join(name).is_file(), "{name}");
        }
        assert_eq!(m.conversation.len(), 2);
        assert_eq!(m.extra.tree.as_ref().unwrap().files.len(), 2);
        assert!(!serde_json::to_string(&m).unwrap().contains(marker));
        // The commit, in either.
        let wip = packed.code.wip.unwrap();
        let listed = git(&["ls-tree", "-r", "--name-only", &wip]);
        assert_eq!(listed, ".gitignore\nlib/new.rs\n");
        // What stayed is named, the index as it was.
        let left: Vec<&str> = packed.skipped.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(left.len(), 4, "{left:?}");
        for n in [".env", "lib/release.properties", "notes/conf.json"] {
            assert!(left.contains(&n), "{n}: {left:?}");
        }
        assert!(git(&["diff", "--cached", "--name-only"]).contains(".env"));
    }
}
