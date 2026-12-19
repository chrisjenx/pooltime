//! The source's side of a move: wind the session down, stop it, pack it and upload the pack
//! ([`start`]); once the target runs it, keep the work in a ref and remove the session here
//! ([`finish`]); or give the move up and run the session here again ([`abort`]).
//!
//! The session is marked as moving from the first step: stops, removals and rewinds are
//! refused, and from the stop on replies too (one would start it again here). A failure after
//! the stop and before the upload starts the session again here (when it was running). After
//! the upload the source never starts it again by itself: only an abort from the server does.

use std::io::{BufRead, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};

use super::{conversation, crons, git, ignored, pack, transfer, AgentMove, MoveCtx, MoveProfile};
use crate::fleet::claude::activity::{CronTracker, LiveCron};
use crate::fleet::claude::rewind::{busy, checkout_top};
use crate::fleet::proto::{ActivityKind, MoveSide, MoveStep, SessionInfo};

/// What the session is told before it moves (the spec's wording).
pub const WIND_DOWN: &str = "This session is about to move to another machine. Finish or stop \
the current step. Stop the background shells, dev servers and subagents you started. Then reply \
with a short handover: what was running, and what you need to start again on the new machine to \
carry on (for example 'watch CI run 123 for PR 45', 'dev server on :3000').";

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
fn folder_of(row: &SessionInfo) -> Option<PathBuf> {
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
                rec.step = MoveStep::WindingDown;
                rec.detail = None;
                ctx.save(rec)?;
                if !rec.force && running && needs_wind_down(&row, &prof.dir, &sid, &cwd).await {
                    rec.detail = Some("waiting for the session to wind down".into());
                    ctx.save(rec)?;
                    rec.handover = wind_down(ctx, prof, &sid).await?;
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
                let running = match prof.cli.session_row(&sid).await {
                    Ok((_, r)) => r,
                    Err(_) => rec.was_running,
                };
                if running {
                    prof.cli.stop(&job).await.context("stopping the session")?;
                }
                rec.step = MoveStep::Packing;
                ctx.save(rec)?;
            }
            MoveStep::Packing => {
                let (cfg, r) = (prof.dir.clone(), rec.clone());
                let (machine, out, bundle) = (
                    ctx.machine.clone(),
                    ctx.file(&rec.id, "pack"),
                    ctx.file(&rec.id, "bundle"),
                );
                let held = ctx.packing.clone().lock_owned().await;
                let packed = tokio::task::spawn_blocking(move || {
                    let _held = held;
                    make_pack(&cfg, &r, &machine, &out, &bundle)
                })
                .await??;
                rec.ref_name = packed.code.wip_ref.clone();
                rec.code = Some(packed.code);
                rec.cron_ids = packed.cron_ids;
                rec.skipped = packed.skipped;
                rec.step = MoveStep::Uploading;
                ctx.save(rec)?;
            }
            MoveStep::Uploading => {
                let file = ctx.file(&rec.id, "pack");
                if !file.is_file() {
                    // Cut off before (an agent restart): pack it again.
                    rec.step = MoveStep::Packing;
                    continue;
                }
                rec.detail = Some("uploading the pack".into());
                ctx.save(rec)?;
                let pack = transfer::upload_pack(&ctx.link, &rec.id, &file)
                    .await
                    .context("uploading the pack")?;
                rec.pack = Some(pack);
                rec.step = MoveStep::Uploaded;
                rec.detail = None;
                ctx.save(rec)?;
                let _ = std::fs::remove_file(&file);
                return Ok(());
            }
            _ => return Ok(()),
        }
    }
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
        !live_crons(&cfg, &sid).is_empty() || !crons::take_for(&cwd, &sid).is_empty()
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

/// Tell the session to wind down and wait (up to the limit) until it answered and is idle with
/// nothing but wake-ups pending; its last text after the message is the handover.
async fn wind_down(ctx: &MoveCtx, prof: &MoveProfile, sid: &str) -> Result<Option<String>> {
    let (cfg, s) = (prof.dir.clone(), sid.to_owned());
    let mark = tokio::task::spawn_blocking(move || {
        conversation::find(&cfg, &s)
            .and_then(|t| std::fs::metadata(t).ok())
            .map_or(0, |m| m.len())
    })
    .await
    .unwrap_or(0);
    prof.cli
        .reply_session(sid, WIND_DOWN)
        .await
        .context("telling the session to wind down")?;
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
                if !busy(&row) {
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

/// `Some` once the transcript has an answer after byte `mark`: its last text (cut to
/// [`HANDOVER_MAX`] characters), when it has one.
fn answer_after(transcript: &Path, mark: u64) -> Option<Option<String>> {
    let mut f = std::fs::File::open(transcript).ok()?;
    f.seek(SeekFrom::Start(mark)).ok()?;
    let mut answered = false;
    let mut last = None;
    for line in std::io::BufReader::new(f)
        .split(b'\n')
        .map_while(|l| l.ok())
    {
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("assistant")
            || v.get("isSidechain").and_then(|s| s.as_bool()) == Some(true)
        {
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

/// What [`make_pack`] made.
struct Packed {
    code: git::CodeState,
    cron_ids: Vec<String>,
    skipped: Vec<crate::fleet::proto::Skipped>,
}

/// Pack the stopped session: refuse a checkout that can't move, keep its work tree in the WIP
/// ref, bundle its commits, and write the pack (conversation, ignored files, crons, hints).
fn make_pack(
    cfg: &Path,
    rec: &AgentMove,
    machine: &str,
    out: &Path,
    bundle: &Path,
) -> Result<Packed> {
    let sid = rec.session_id.as_str();
    let cwd = rec
        .workdir
        .clone()
        .context("the session's folder is not known")?;
    let top = checkout_top(&cwd)?.context(
        "the session's folder is not in a git checkout; moving such a session is not supported",
    )?;
    if let Some(why) = git::refuse_reason(&top) {
        bail!("{why}");
    }
    let code = git::capture(&top, &cwd, &rec.id, sid)?;
    let transcript =
        conversation::find(cfg, sid).context("the session's transcript is not on this machine")?;
    let canon_top = top.canonicalize().unwrap_or_else(|_| top.clone());
    let mut written = conversation::written_paths(&transcript, &canon_top);
    if canon_top != top {
        written.extend(conversation::written_paths(&transcript, &top));
        written.sort();
        written.dedup();
    }
    let sel = ignored::select(&top, &written);
    let conv = conversation::files(cfg, sid);
    let durable = crons::take_for(&cwd, sid);
    let session_crons: Vec<LiveCron> = {
        let mut t = CronTracker::default();
        if let Ok(f) = std::fs::File::open(&transcript) {
            for line in std::io::BufReader::new(f)
                .split(b'\n')
                .map_while(|l| l.ok())
            {
                t.feed(&line);
            }
        }
        t.live_jobs().into_iter().filter(|c| !c.durable).collect()
    };
    let name = rec
        .job_id
        .as_deref()
        .and_then(|j| crate::fleet::claude::state::read(cfg, j))
        .and_then(|s| s.name)
        .unwrap_or_else(|| "moved session".into());
    git::bundle(&code, bundle)?;
    let manifest = pack::Manifest {
        version: pack::VERSION,
        move_id: rec.id.clone(),
        session_id: sid.to_owned(),
        name,
        model: None,
        from_machine: machine.to_owned(),
        old_cwd: cwd.clone(),
        code: Some(code.clone()),
        ignored: sel.files.clone(),
        skipped: sel.skipped.clone(),
        conversation: conv.iter().map(|(_, n)| n.clone()).collect(),
        durable_crons: durable.clone(),
        session_crons,
        in_flight: conversation::in_flight(&transcript),
        handover: rec.handover.clone(),
    };
    let written = pack::write(&manifest, Some(bundle), Some(&top), &conv, out);
    let _ = std::fs::remove_file(bundle);
    written?;
    let mut skipped = sel.skipped;
    skipped.truncate(SKIPPED_MAX);
    Ok(Packed {
        code,
        cron_ids: durable.into_iter().map(|t| t.id).collect(),
        skipped,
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

/// Drop the move's WIP ref (`refs/pooltime/moving/<session>/<move>`) and the files it made here.
fn drop_leftovers(ctx: &MoveCtx, rec: &AgentMove) {
    let _ = std::fs::remove_file(ctx.file(&rec.id, "pack"));
    let _ = std::fs::remove_file(ctx.file(&rec.id, "bundle"));
    let Some(cwd) = rec.workdir.as_deref().filter(|c| c.is_dir()) else {
        return;
    };
    let Ok(Some(top)) = checkout_top(cwd) else {
        return;
    };
    let name = format!("refs/pooltime/moving/{}/{}", rec.session_id, rec.id);
    let _ = super::git_out(&top, &["update-ref", "-d", &name]);
}

/// A step failed: start the session again when the move stopped it, unmark it, say why.
async fn fail(ctx: &MoveCtx, prof: Option<&MoveProfile>, rec: &mut AgentMove, e: anyhow::Error) {
    let stopped = matches!(
        rec.step,
        MoveStep::Stopping | MoveStep::Packing | MoveStep::Uploading
    );
    let mut outcome = "the session was left as it was";
    if stopped && rec.was_running {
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
    drop_leftovers(ctx, rec);
    let what = step_word(rec.step);
    tracing::warn!(move_id = %rec.id, step = what, error = %format!("{e:#}"), "a move failed");
    rec.error = Some(format!("{what} failed: {e:#}; {outcome}"));
    rec.step = MoveStep::Failed;
    rec.detail = None;
    if let Err(e) = ctx.save(rec) {
        tracing::warn!(move_id = %rec.id, "{e:#}");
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

async fn finish_drive(ctx: &MoveCtx, id: &str) {
    let Some(mut rec) = ctx.moves.get(id) else {
        return;
    };
    rec.step = MoveStep::CleaningUp;
    rec.error = None;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
    let res = match ctx.profile(rec.profile.as_deref()) {
        Ok(p) => {
            let p = p.clone();
            clean_up(ctx, &p, &mut rec).await
        }
        Err(e) => Err(e),
    };
    // Only done unmarks the session: until then its stopped job is still here, and a reply
    // must not start it again. The server sends the finish again (and so does a restart).
    match res {
        Ok(Cleaned::Done) => {
            rec.step = MoveStep::Done;
            rec.detail = None;
        }
        Ok(Cleaned::Kept(why)) => {
            tracing::warn!(move_id = %id, "a moved session's source is kept: {why}");
            rec.detail = Some(why.clone());
            rec.error = Some(why);
        }
        Err(e) => {
            tracing::warn!(move_id = %id, error = %format!("{e:#}"), "a moved session's cleanup failed; it is tried again");
            let why = format!("cleaning up failed (tried again): {e:#}");
            rec.detail = Some(why.clone());
            rec.error = Some(why);
        }
    }
    let _ = std::fs::remove_file(ctx.file(id, "pack"));
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
}

/// How a cleanup ended.
enum Cleaned {
    Done,
    /// The job and its folder stay (why): removing them would lose work.
    Kept(String),
}

/// Keep the moved work in `refs/pooltime/moved/…`, then remove the moved durable crons and the
/// job with its worktree (`claude rm` removes the worktree Claude Code made for it, unpushed
/// commits included), but only when the moved ref holds everything in that worktree.
async fn clean_up(ctx: &MoveCtx, prof: &MoveProfile, rec: &mut AgentMove) -> Result<Cleaned> {
    let sid = rec.session_id.clone();
    let cwd = rec.workdir.clone().filter(|c| c.is_dir());
    let top = cwd.as_deref().and_then(|c| checkout_top(c).ok().flatten());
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
            "the moved work could not be kept in a ref here (its folder is gone); remove the \
             session by hand"
                .into(),
        ));
    }
    // Looked at before anything here changes it. `None`: the
    // folder is gone (nothing in it to lose) or is not one Claude Code made (rm leaves it).
    let worktree = match (&top, &rec.code) {
        (Some(top), Some(code)) => match removable_worktree(top, code) {
            Removable::Yes(main) => Some(main),
            Removable::NotClaudes => None,
            Removable::Changed(why) => {
                return Ok(Cleaned::Kept(format!(
                    "the session's worktree changed after the move ({why}); remove it by hand"
                )))
            }
        },
        _ => None,
    };
    if let Some(job) = rec.job_id.clone() {
        let here =
            crate::fleet::claude::jobfiles::job_path(&prof.dir, &job).is_some_and(|p| p.is_dir());
        if here {
            prof.cli
                .remove_discarding(&job)
                .await
                .context("removing the session's job")?;
        }
    }
    if let (Some(main), Some(top)) = (worktree, top.filter(|t| t.is_dir())) {
        let t = top.to_string_lossy().into_owned();
        super::git_out(&main, &["worktree", "remove", "--force", &t])
            .context("removing the session's worktree")?;
    }
    // Last: a try again after a failure above still finds the folder as packed.
    if let Some(cwd) = cwd.filter(|c| c.is_dir()) {
        crons::remove_from(&cwd, &rec.cron_ids).context("removing the moved schedules")?;
    }
    Ok(Cleaned::Done)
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
/// `<main>/.claude/worktrees/`) whose HEAD and work tree are as packed.
fn removable_worktree(top: &Path, code: &git::CodeState) -> Removable {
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
        if work_tree(top)? != want {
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

/// The tree of `top`'s work tree now (tracked and untracked, not-ignored files), built in a
/// temporary index.
fn work_tree(top: &Path) -> Result<String> {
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
    run(&["write-tree"])
}

/// `MoveAbort` on the source: drop the WIP ref, start the session again when the move stopped
/// it, unmark it. A finished move is reported again.
pub fn abort(ctx: &Arc<MoveCtx>, id: &str) -> Result<()> {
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
        // A pack being made when the abort came finishes first, then goes.
        let _packed = ctx.packing.lock().await;
        drop_leftovers(ctx, &rec);
    }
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
    rec.step = MoveStep::Aborted;
    if let Err(e) = ctx.save(&mut rec) {
        tracing::warn!(move_id = %id, "{e:#}");
    }
}
