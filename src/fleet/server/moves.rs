//! Moving a session between machines: the server's record of each move ([`MoveStore`],
//! `moves.json`), the pure state machine that advances it ([`advance`]), and the driver that
//! feeds it the agents' reports and a timer and carries out what it decides.
//!
//! The original wins until the copy confirms: ownership of the session changes only when the
//! server has durably recorded the commit (the target reported `prepared`). Before that an abort
//! respawns the session on the source; after it the target owns the session, a failed start is
//! retried there, and the source only ever cleans up.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::registry::{Arrival, MoveOverlay};
use super::FleetState;
use crate::fleet::proto::{
    CheckFinding, CheckKind, Command, CommandResult, GitPlan, GitPushed, GitRoutes, GitWay,
    MoveProgress, MoveSide, MoveStep, MoveSurvey, Moving, PackRef, Skipped, UploadState,
};

/// How long each machine has to answer its part of a move's check, from when it was first
/// asked. One that doesn't is not checked: a real move goes on without its answer.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(45);
/// The longest anything waits for a move's check: both sides' deadlines and a few seconds.
pub const CHECK_WAIT: Duration = Duration::from_secs(2 * CHECK_TIMEOUT.as_secs() + 5);
/// A check's question not answered is asked again this often (within [`CHECK_TIMEOUT`]).
pub const CHECK_RESEND: Duration = Duration::from_secs(20);

/// How often moves still checking are ticked: every second at most, so a check's resends
/// ([`CHECK_RESEND`]) and deadlines ([`CHECK_TIMEOUT`]) hold without anyone waiting on it.
fn check_tick(tick: Duration) -> Duration {
    tick.min(Duration::from_secs(1))
}

/// How long the target has to report `prepared` after the pack is uploaded.
pub const PREPARE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Progress the target reported this recently (downloading, cloning, unpacking) holds the
/// prepare deadline off.
pub const PROGRESS_FRESH: Duration = Duration::from_secs(5 * 60);
/// A start on the target failing after the commit is pushed ("Move stuck") again this often
/// while it keeps failing.
pub const STUCK_REMIND: Duration = Duration::from_secs(30 * 60);
/// A command a side has not acted on is sent again this often (each is idempotent per move).
pub const RESEND_EVERY: Duration = Duration::from_secs(2 * 60);
/// A move that ended with an error or a warning shows it on the session's row this long.
pub const SHOW_FAILED: Duration = Duration::from_secs(30 * 60);
/// A target unpacking (no transfer, only local work) without a change of its step or detail
/// this long is taken as hung, however alive its agent is.
pub const UNPACK_STALL: Duration = Duration::from_secs(15 * 60);
/// However alive and busy its target, a move not prepared this long after its upload is given
/// up.
pub const PREPARE_CAP: Duration = Duration::from_secs(2 * 3600);
/// An owner's abort of a move whose source has been unheard of this long ends it at once.
pub const SOURCE_AWAY: Duration = Duration::from_secs(10 * 60);
/// [`MoveRecord::detail`] of a move aborted while its source was away.
pub const SOURCE_AWAY_DETAIL: &str = "the source is offline; it will be told when it returns";
/// Ended moves are kept this long, then forgotten.
pub const KEEP_ENDED: Duration = Duration::from_secs(7 * 24 * 3600);
/// How often the driver ticks every active move (deadlines, resends).
pub const TICK_EVERY: Duration = Duration::from_secs(30);

/// How long after a moved session runs on its target the target's reports may still lack it: they
/// follow within a second or two.
pub const ARRIVING: Duration = Duration::from_secs(10);

/// How often the server's move driver ticks and resends: [`TICK_EVERY`] and [`RESEND_EVERY`]
/// unless a test needs them faster ([`super::Settings::move_timing`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveTiming {
    pub tick: Duration,
    pub resend: Duration,
}

impl Default for MoveTiming {
    fn default() -> MoveTiming {
        MoveTiming {
            tick: TICK_EVERY,
            resend: RESEND_EVERY,
        }
    }
}

/// How long the driver waits for an agent's answer to a move command before forgetting it (a
/// tick sends it again when it still matters).
const ANSWER_WAIT: Duration = Duration::from_secs(10 * 60);

const MOVES_FILE: &str = "moves.json";

/// One move as the server records it. Times are RFC 3339 in JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MoveRecord {
    pub id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The source machine.
    pub from: String,
    /// The target machine.
    pub to: String,
    /// Where the whole move is.
    pub state: MoveStep,
    /// Progress for people (`cloning 40%`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The target's warning when it took the session over (`schedule not restored`): the
    /// detail once the source's cleanup notes are gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_warning: Option<String>,
    /// The source's uploaded pack, once complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<PackRef>,
    #[serde(with = "humantime_serde")]
    pub created_at: SystemTime,
    /// Last change of `state`, `detail` or `error`.
    #[serde(with = "humantime_serde")]
    pub updated_at: SystemTime,
    /// When the server recorded the commit: from then on the target owns the session.
    #[serde(default, with = "humantime_serde")]
    pub committed_at: Option<SystemTime>,
    /// The target reports it started the session's job.
    #[serde(default)]
    pub target_started: bool,
    /// The source has finished its part (cleaned up after the commit, or aborted before it).
    #[serde(default)]
    pub source_done: bool,
    /// The target has finished its part (runs the session, or aborted).
    #[serde(default)]
    pub target_done: bool,
    /// When the target said that the session runs there. Older records lack it.
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub arrived_at: Option<SystemTime>,
    #[serde(default)]
    pub force: bool,
    /// Both machines copy a move's files with `rsync` over fleet SSH, and the target takes
    /// shells from the source ([`crate::fleet::proto::capability::MOVE_RSYNC`]): the source is
    /// asked to (it falls back to the whole pack by itself).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rsync: bool,
    /// Both machines move the whole work tree ([`crate::fleet::proto::capability::MOVE_TREE`]):
    /// the source is asked to (and the check measures the whole tree).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tree: bool,
    /// Both machines send the commits with git
    /// ([`crate::fleet::proto::capability::MOVE_GIT_SSH`]), over these SSH routes (the git
    /// remote is always the last way).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitRoutes>,
    /// When the source was last asked to put the commits on the git remote for the target
    /// ([`Command::MoveGitPush`]).
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub git_asked_at: Option<SystemTime>,
    /// The source's answer, passed on to the target ([`Command::MoveGitPushed`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_answer: Option<GitPushed>,
    /// The target checks the move before the session is told anything
    /// ([`crate::fleet::proto::capability::MOVE_CHECK`]): the move starts at
    /// [`MoveStep::Checking`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check: bool,
    /// The target closes its record once told the session runs there
    /// ([`crate::fleet::proto::capability::MOVE_CLOSE`]): it is sent
    /// [`Command::MoveFinish`] too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub close_target: bool,
    /// The source's cleanup gave up and the session's old copy (a stopped job) is still there:
    /// the record is kept, and with it the target as the session's holder, until the source
    /// reports the copy gone (else that stopped job could take the session's row back).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kept: bool,
    /// The source checks its side first (it lists `move_check` too).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub survey_source: bool,
    /// Only the check runs (`pooltime fleet move --check`): nothing is moved, and the session's
    /// row never shows it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_only: bool,
    /// The source's answer to the check, once in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survey: Option<MoveSurvey>,
    /// The target answered the check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked: bool,
    /// What the check found, the source's first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<CheckFinding>,
    /// When the target was first asked its part of the check (its deadline counts from here).
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub check_asked_at: Option<SystemTime>,
    /// The machines whose part of the check is missing (no answer in time, or they could not
    /// check): the move went on without it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_checked: Vec<String>,
    /// The session's name, passed on resume.
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The target's name for the session's repo (or the repo to clone it as).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The GitHub project the target clones first, when it has no copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clone: Option<String>,
    /// When the pack was uploaded: the prepare deadline counts from here.
    #[serde(default, with = "humantime_serde")]
    pub uploaded_at: Option<SystemTime>,
    /// When a command last went to the source.
    #[serde(default, with = "humantime_serde")]
    pub source_sent_at: Option<SystemTime>,
    /// When a command last went to the target.
    #[serde(default, with = "humantime_serde")]
    pub target_sent_at: Option<SystemTime>,
    /// Ignored files the pack left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<Skipped>,
    /// When "Move stuck" was last pushed (a start failing on the target after the commit).
    #[serde(
        default,
        with = "humantime_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub stuck_notified_at: Option<SystemTime>,
    /// When the target last reported this move (held in memory only: a server restarted takes
    /// the record as just seen).
    #[serde(skip)]
    pub target_seen_at: Option<SystemTime>,
}

/// Why a machine's part of a check is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckMiss {
    /// Its agent refused the check (said why in its error, kept in the server's log): blocks.
    Refused,
    /// Its agent answered without a check (too old to check): blocks, naming it.
    Unsupported,
}

/// What can happen to a move.
#[derive(Clone, Debug, PartialEq)]
pub enum MoveEvent {
    SourceReport(MoveProgress),
    TargetReport(MoveProgress),
    AbortRequested,
    /// The owner aborts while the source has been away over [`SOURCE_AWAY`]: the move ends at
    /// once, and the source is told when it next reports.
    AbortSourceAway,
    /// The source answered the check's [`Command::MoveSurvey`] (`Err`: it could not, saying
    /// why).
    Surveyed(Result<MoveSurvey, CheckMiss>),
    /// The target answered the check's [`Command::MoveCheck`].
    Checked(Result<Vec<CheckFinding>, CheckMiss>),
    /// The one waiting for the check went away or gave up: a move still checking is aborted,
    /// any other is left as it is (a passed check's move goes on). Decided under the store
    /// lock, so it can't race a tick that ends the check.
    CallerGone,
    /// The source has no old copy of the session any more that it kept: its reports stopped
    /// listing the move (its agent's state was wiped, say), or it left the fleet.
    KeptGone,
    Tick,
}

/// What the driver does after a step, in order.
// A few at a time, short-lived: not worth boxing the command.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum MoveAction {
    Send {
        machine: String,
        command: Command,
    },
    /// Delete the pack upload with this id.
    DeletePack(String),
    /// The target now holds the session (its committed record already says so).
    SwitchHolder {
        session_id: String,
        to: String,
    },
    /// Push "Moved to <machine>" or "Move failed", as the record's state says.
    Notify,
}

/// The finding texts of a check, the blocking ones (or the others) only.
pub fn finding_texts(findings: &[CheckFinding], blocking: bool) -> Vec<&str> {
    findings
        .iter()
        .filter(|f| f.blocking == blocking)
        .map(|f| f.text.as_str())
        .collect()
}

impl MoveRecord {
    /// A new move of `session_id` from `from` to `to`, just asked for.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        session_id: String,
        from: String,
        to: String,
        force: bool,
        name: String,
        profile: Option<String>,
        repo: Option<String>,
        clone: Option<String>,
        now: SystemTime,
    ) -> MoveRecord {
        MoveRecord {
            id,
            session_id,
            profile,
            from,
            to,
            state: MoveStep::Requested,
            detail: None,
            error: None,
            target_warning: None,
            pack: None,
            created_at: now,
            updated_at: now,
            committed_at: None,
            target_started: false,
            source_done: false,
            target_done: false,
            arrived_at: None,
            force,
            rsync: false,
            tree: false,
            git: None,
            git_asked_at: None,
            git_answer: None,
            check: false,
            close_target: false,
            kept: false,
            survey_source: false,
            check_only: false,
            survey: None,
            checked: false,
            findings: Vec::new(),
            check_asked_at: None,
            not_checked: Vec::new(),
            name,
            model: None,
            repo,
            clone,
            uploaded_at: None,
            source_sent_at: None,
            target_sent_at: None,
            skipped: Vec::new(),
            stuck_notified_at: None,
            target_seen_at: None,
        }
    }

    /// The record without what is held in memory only (to tell a change worth writing).
    fn durable(&self) -> MoveRecord {
        MoveRecord {
            target_seen_at: None,
            ..self.clone()
        }
    }

    /// Done, aborted or failed: nothing more happens.
    pub fn ended(&self) -> bool {
        matches!(
            self.state,
            MoveStep::Done | MoveStep::Aborted | MoveStep::Failed
        )
    }

    pub fn committed(&self) -> bool {
        self.committed_at.is_some()
    }

    /// Under way for the session: not ended, and not committed with the target running it (a
    /// source that never cleans up then blocks nothing; it is told again when it reports).
    pub fn in_progress(&self) -> bool {
        !self.ended() && !(self.committed() && self.target_done)
    }

    /// Whether the session of this committed move is on its target.
    fn arrival(&self, now: SystemTime) -> Arrival {
        match self.arrived_at {
            _ if !self.target_done => Arrival::Awaited,
            Some(at) if since(at, now) < ARRIVING => Arrival::Arriving,
            _ => Arrival::Arrived,
        }
    }

    /// The command that starts the move on the source.
    pub fn start_command(&self) -> Command {
        Command::MoveStart {
            move_id: self.id.clone(),
            session_id: self.session_id.clone(),
            to: self.to.clone(),
            force: self.force,
            rsync: self.rsync,
            tree: self.tree,
            git: self.git.map(|_| GitPlan {
                way: self.git_way(),
                repo: self.repo.clone(),
            }),
        }
    }

    /// The way the commits go first: the one the check found, else not known (the target
    /// tries ssh, then the commits' bundle the pack carries, then the git remote). Trust
    /// between the machines alone says nothing of whether ssh works.
    pub fn git_way(&self) -> GitWay {
        self.findings
            .iter()
            .filter(|f| f.kind == CheckKind::GitPath && !f.blocking)
            .find_map(|f| f.way)
            .unwrap_or(GitWay::Unknown)
    }

    /// The command the move starts with, and the side it goes to: the check's first question
    /// while it checks, else the start on the source.
    pub fn first_command(&self) -> (MoveSide, Command) {
        if self.state != MoveStep::Checking {
            (MoveSide::Source, self.start_command())
        } else if self.awaits_survey() {
            (MoveSide::Source, self.survey_command())
        } else {
            (MoveSide::Target, self.check_command())
        }
    }

    /// Checking, and the source's answer is still to come.
    fn awaits_survey(&self) -> bool {
        self.state == MoveStep::Checking
            && self.survey_source
            && self.survey.is_none()
            && !self.not_checked.contains(&self.from)
    }

    fn survey_command(&self) -> Command {
        Command::MoveSurvey {
            move_id: self.id.clone(),
            session_id: self.session_id.clone(),
            to: self.to.clone(),
            rsync: self.rsync,
            tree: self.tree,
            git: self.git,
        }
    }

    fn check_command(&self) -> Command {
        Command::MoveCheck {
            move_id: self.id.clone(),
            session_id: self.session_id.clone(),
            from: self.from.clone(),
            profile: self.profile.clone(),
            repo: self.repo.clone(),
            clone: self.clone.clone(),
            survey: self.survey.clone(),
            rsync: self.rsync,
            tree: self.tree,
            git: self.git,
        }
    }

    fn unpack_command(&self, pack: PackRef) -> Command {
        Command::MoveUnpack {
            move_id: self.id.clone(),
            session_id: self.session_id.clone(),
            from: self.from.clone(),
            pack,
            name: self.name.clone(),
            model: self.model.clone(),
            profile: self.profile.clone(),
            repo: self.repo.clone(),
            clone: self.clone.clone(),
        }
    }

    /// The session row's view of it.
    pub fn moving(&self) -> Moving {
        Moving {
            move_id: self.id.clone(),
            to: self.to.clone(),
            from: self.from.clone(),
            step: self.state,
            detail: self.detail.clone(),
            error: self.error.clone(),
            started_at: humantime_serde::re::humantime::format_rfc3339_seconds(self.created_at)
                .to_string(),
        }
    }
}

/// Why an owner's abort is refused, if it is: once committed, the target owns the session.
pub fn abort_refusal(rec: &MoveRecord) -> Option<String> {
    if rec.committed() {
        Some("already moved".into())
    } else if rec.ended() {
        Some(format!("the move already ended ({})", step_word(rec.state)))
    } else {
        None
    }
}

fn step_word(s: MoveStep) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn pre_upload(s: MoveStep) -> bool {
    matches!(
        s,
        MoveStep::Requested
            | MoveStep::WindingDown
            | MoveStep::Stopping
            | MoveStep::Packing
            | MoveStep::Uploading
    )
}

/// The target's steps while it gets the session ready.
fn target_progress(s: MoveStep) -> bool {
    matches!(
        s,
        MoveStep::Downloading | MoveStep::Cloning | MoveStep::Unpacking
    )
}

fn aborting(s: MoveStep) -> bool {
    matches!(s, MoveStep::Aborting | MoveStep::Aborted | MoveStep::Failed)
}

/// `at` is unset or `every` ago.
fn due(at: Option<SystemTime>, now: SystemTime, every: Duration) -> bool {
    at.is_none_or(|t| now.duration_since(t).unwrap_or_default() >= every)
}

fn since(at: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(at).unwrap_or_default()
}

/// Advance `rec` by `ev` at `now`: the next record (to persist before acting) and the actions.
pub fn advance(rec: &MoveRecord, ev: MoveEvent, now: SystemTime) -> (MoveRecord, Vec<MoveAction>) {
    advance_every(rec, ev, now, RESEND_EVERY)
}

/// [`advance`], sending a command a side has not acted on again every `resend`.
pub fn advance_every(
    rec: &MoveRecord,
    ev: MoveEvent,
    now: SystemTime,
    resend: Duration,
) -> (MoveRecord, Vec<MoveAction>) {
    let mut r = rec.clone();
    let mut out = Vec::new();
    match ev {
        MoveEvent::SourceReport(p) => from_source(&mut r, p, (now, resend), &mut out),
        MoveEvent::TargetReport(p) => from_target(&mut r, p, (now, resend), &mut out),
        // Only checked so far: nothing to undo anywhere.
        MoveEvent::AbortRequested | MoveEvent::AbortSourceAway | MoveEvent::CallerGone
            if r.state == MoveStep::Checking =>
        {
            r.state = MoveStep::Aborted;
            r.detail = None;
            (r.source_done, r.target_done) = (true, true);
        }
        MoveEvent::Surveyed(res) => surveyed(&mut r, res, now, &mut out),
        MoveEvent::Checked(res) => checked(&mut r, res, now, &mut out),
        MoveEvent::CallerGone => {}
        MoveEvent::AbortRequested => {
            if abort_refusal(&r).is_none() && r.state != MoveStep::Aborting {
                begin_abort(&mut r, None, (true, true), now, &mut out);
            }
        }
        MoveEvent::AbortSourceAway => {
            if abort_refusal(&r).is_none() {
                if r.state != MoveStep::Aborting {
                    begin_abort(&mut r, None, (true, true), now, &mut out);
                }
                r.state = MoveStep::Aborted;
                r.detail = Some(SOURCE_AWAY_DETAIL.into());
            }
        }
        MoveEvent::Tick => tick(&mut r, (now, resend), &mut out),
        MoveEvent::KeptGone => r.kept = false,
    }
    if (r.state, &r.detail, &r.error, r.kept) != (rec.state, &rec.detail, &rec.error, rec.kept) {
        r.updated_at = now;
    }
    (r, out)
}

fn send(
    r: &mut MoveRecord,
    side: MoveSide,
    command: Command,
    now: SystemTime,
    out: &mut Vec<MoveAction>,
) {
    let machine = match side {
        MoveSide::Source => {
            r.source_sent_at = Some(now);
            r.from.clone()
        }
        MoveSide::Target => {
            r.target_sent_at = Some(now);
            r.to.clone()
        }
        MoveSide::Unknown => return,
    };
    out.push(MoveAction::Send { machine, command });
}

fn abort_command(r: &MoveRecord) -> Command {
    Command::MoveAbort {
        move_id: r.id.clone(),
        reason: r.error.clone(),
    }
}

/// Give the move up before its commit: both sides undo (`tell` says which still need telling),
/// the pack goes, and a failure (`error`) is pushed.
fn begin_abort(
    r: &mut MoveRecord,
    error: Option<String>,
    (tell_source, tell_target): (bool, bool),
    now: SystemTime,
    out: &mut Vec<MoveAction>,
) {
    r.state = MoveStep::Aborting;
    r.detail = None;
    let failed = error.is_some();
    if error.is_some() {
        r.error = error;
    }
    if tell_source {
        send(r, MoveSide::Source, abort_command(r), now, out);
    }
    if tell_target {
        send(r, MoveSide::Target, abort_command(r), now, out);
    }
    if let Some(p) = &r.pack {
        out.push(MoveAction::DeletePack(p.upload_id.clone()));
    }
    if failed {
        out.push(MoveAction::Notify);
    }
}

/// The source's answer to the check: a blocking finding ends the move, else the target is
/// asked. No answer (an error) leaves the source's side not checked.
fn surveyed(
    r: &mut MoveRecord,
    res: Result<MoveSurvey, CheckMiss>,
    now: SystemTime,
    out: &mut Vec<MoveAction>,
) {
    if !r.awaits_survey() {
        return;
    }
    match res {
        Ok(s) => {
            r.findings.extend(s.findings.iter().cloned());
            r.survey = Some(s);
            if r.findings.iter().any(|f| f.blocking) {
                end_check(r, None, out);
                return;
            }
            ask_target(r, now, out);
        }
        Err(CheckMiss::Refused) => {
            let f = refused(&r.from);
            r.findings.push(f);
            end_check(r, None, out);
        }
        Err(CheckMiss::Unsupported) => {
            let f = too_old(&r.from);
            r.findings.push(f);
            end_check(r, None, out);
        }
    }
}

/// The blocking finding of a machine whose agent answered without a check: too old to move a
/// session the only way there is now.
fn too_old(machine: &str) -> CheckFinding {
    CheckFinding::block(
        crate::fleet::proto::CheckKind::Agent,
        format!("{machine} needs a newer pooltime (update the fleet)"),
    )
}

/// The blocking finding of a machine that refused the check (its words are in the server's
/// log: they may name paths).
fn refused(machine: &str) -> CheckFinding {
    CheckFinding::block(
        crate::fleet::proto::CheckKind::Agent,
        format!("{machine} refused to check the move (the fleet server's log says why)"),
    )
}

/// Ask the target its part of the check.
fn ask_target(r: &mut MoveRecord, now: SystemTime, out: &mut Vec<MoveAction>) {
    r.detail = Some(format!("checking on {}", r.to));
    r.check_asked_at = Some(now);
    let cmd = r.check_command();
    send(r, MoveSide::Target, cmd, now, out);
}

/// `side`'s part of the check is missing (`why`): noted on the record, never blocking.
fn not_checked(r: &mut MoveRecord, side: MoveSide, why: &str) {
    let m = if side == MoveSide::Source {
        r.from.clone()
    } else {
        r.to.clone()
    };
    r.findings.push(CheckFinding::note(
        crate::fleet::proto::CheckKind::Agent,
        format!("not checked on {m} ({why})"),
    ));
    if !r.not_checked.contains(&m) {
        r.not_checked.push(m);
    }
}

/// The target's answer to the check: a blocking finding ends the move, a dry run ends, else the
/// source is told to start. No answer (an error) leaves the target's side not checked.
fn checked(
    r: &mut MoveRecord,
    res: Result<Vec<CheckFinding>, CheckMiss>,
    now: SystemTime,
    out: &mut Vec<MoveAction>,
) {
    if r.state != MoveStep::Checking || r.checked || r.awaits_survey() {
        return;
    }
    r.checked = true;
    match res {
        Ok(found) => r.findings.extend(found),
        Err(CheckMiss::Refused) => {
            let f = refused(&r.to);
            r.findings.push(f);
        }
        Err(CheckMiss::Unsupported) => {
            let f = too_old(&r.to);
            r.findings.push(f);
        }
    }
    after_check(r, now, out);
}

/// Both parts in (or given up): end at a blocking finding or for a dry run, else start.
fn after_check(r: &mut MoveRecord, now: SystemTime, out: &mut Vec<MoveAction>) {
    if r.check_only || r.findings.iter().any(|f| f.blocking) {
        end_check(r, None, out);
        return;
    }
    r.state = MoveStep::Requested;
    r.detail = None;
    let cmd = r.start_command();
    send(r, MoveSide::Source, cmd, now, out);
}

/// End a dry run's check before anyone is asked (a machine too old to move the session, its
/// finding on the record): failed, nothing sent.
pub(crate) fn end_check_now(r: &mut MoveRecord) {
    let mut out = Vec::new();
    end_check(r, None, &mut out);
}

/// End a move at its check, nothing having been said to the session or done anywhere: failed
/// with `error` or the blocking findings, else (a dry run) done, saying which machines were
/// not checked. A real move's failure is pushed.
fn end_check(r: &mut MoveRecord, error: Option<String>, out: &mut Vec<MoveAction>) {
    (r.source_done, r.target_done) = (true, true);
    r.detail = None;
    let blocking = finding_texts(&r.findings, true);
    let error = error.or_else(|| {
        (!blocking.is_empty()).then(|| format!("the move can't go ahead: {}", blocking.join("; ")))
    });
    match error {
        Some(e) => {
            r.state = MoveStep::Failed;
            r.error = Some(e);
            if !r.check_only {
                out.push(MoveAction::Notify);
            }
        }
        None => {
            r.state = MoveStep::Done;
            r.detail = Some(if r.not_checked.is_empty() {
                "the check passed".into()
            } else {
                format!(
                    "not checked ({} did not answer)",
                    r.not_checked.join(" and ")
                )
            });
        }
    }
}

fn from_source(
    r: &mut MoveRecord,
    p: MoveProgress,
    (now, resend): (SystemTime, Duration),
    out: &mut Vec<MoveAction>,
) {
    // Nothing was asked of the source but the check (answered as a command): a stray report
    // can't begin an abort.
    if r.state == MoveStep::Checking {
        return;
    }
    if r.committed() {
        match p.step {
            MoveStep::Done => {
                r.source_done = true;
                // An old copy kept there: the owner hears of it once; it holds the record until
                // the source says it is gone.
                if p.kept && !r.kept {
                    out.push(MoveAction::Notify);
                }
                r.kept = p.kept;
                if r.target_done {
                    r.state = MoveStep::Done;
                    // Cleaned up: its notes go; the target's warning and what the source says
                    // it left (files kept aside, branches not moved) stay.
                    let notes: Vec<String> = [r.target_warning.clone(), p.detail]
                        .into_iter()
                        .flatten()
                        .collect();
                    r.detail = (!notes.is_empty()).then(|| notes.join("; "));
                    r.error = None;
                }
            }
            // Every report of the cleanup says how it goes: kept by hand, or a failed try.
            MoveStep::CleaningUp if r.target_done && !r.source_done => {
                if r.state == MoveStep::Running {
                    r.state = MoveStep::CleaningUp;
                }
                r.detail = p.detail.or_else(|| r.target_warning.clone());
                r.error = p.error;
                // Not done yet: it is told again, and tries again.
                if due(r.source_sent_at, now, resend) {
                    let cmd = Command::MoveFinish {
                        move_id: r.id.clone(),
                    };
                    send(r, MoveSide::Source, cmd, now, out);
                }
            }
            MoveStep::Failed => {
                r.error = Some(
                    p.error
                        .unwrap_or_else(|| format!("cleaning up on {} failed", r.from)),
                );
            }
            // Back after the target took over: it still has to clean up.
            _ if r.target_done && !r.source_done && due(r.source_sent_at, now, resend) => {
                let cmd = Command::MoveFinish {
                    move_id: r.id.clone(),
                };
                send(r, MoveSide::Source, cmd, now, out);
            }
            _ => {}
        }
        return;
    }
    if aborting(r.state) {
        match p.step {
            MoveStep::Aborted => {
                r.source_done = true;
                if r.state == MoveStep::Aborting {
                    r.state = MoveStep::Aborted;
                }
                if r.detail.as_deref() == Some(SOURCE_AWAY_DETAIL) {
                    r.detail = None;
                }
            }
            MoveStep::Failed if r.state == MoveStep::Aborting => {
                // A failure the abort began with was pushed then: once is enough.
                let told = r.error.is_some();
                r.state = MoveStep::Failed;
                r.error = p.error.or(r.error.take());
                if !told {
                    out.push(MoveAction::Notify);
                }
            }
            MoveStep::Failed => {}
            // It still thinks the move is on: tell it again.
            _ if due(r.source_sent_at, now, resend) => {
                send(r, MoveSide::Source, abort_command(r), now, out);
            }
            _ => {}
        }
        return;
    }
    // The source's answer to the target's ask for the commits on the git remote: passed on.
    if let Some(answer) = p.git_pushed.clone() {
        if r.git_asked_at.is_some() && r.git_answer.is_none() {
            r.git_answer = Some(answer.clone());
            let cmd = Command::MoveGitPushed {
                move_id: r.id.clone(),
                answer,
            };
            send(r, MoveSide::Target, cmd, now, out);
        }
    }
    match p.step {
        MoveStep::WindingDown | MoveStep::Stopping | MoveStep::Packing | MoveStep::Uploading
            if pre_upload(r.state) =>
        {
            r.state = p.step;
            r.detail = p.detail;
        }
        MoveStep::Uploaded if pre_upload(r.state) => {
            // Only a pack the server holds complete for this move (the driver checks).
            let Some(pack) = p.pack else { return };
            r.pack = Some(pack.clone());
            r.uploaded_at = Some(now);
            r.state = MoveStep::Uploaded;
            // A warning of the source's (other branches not moved), else nothing.
            r.detail = p.detail;
            r.skipped = p.skipped;
            let cmd = r.unpack_command(pack);
            send(r, MoveSide::Target, cmd, now, out);
        }
        MoveStep::Failed | MoveStep::Aborted => {
            let error = p
                .error
                .unwrap_or_else(|| format!("the move stopped on {}", r.from));
            let gone = p.step == MoveStep::Aborted;
            begin_abort(r, Some(error), (!gone, true), now, out);
            if gone {
                r.source_done = true;
                r.state = MoveStep::Aborted;
            }
        }
        _ => {}
    }
}

fn from_target(
    r: &mut MoveRecord,
    p: MoveProgress,
    (now, resend): (SystemTime, Duration),
    out: &mut Vec<MoveAction>,
) {
    // Once started, always started: Go is never sent to a job that ran.
    r.target_started |= p.started_job;
    // Heard from: a target still downloading or cloning holds the prepare deadline off.
    r.target_seen_at = Some(now);
    if r.state == MoveStep::Checking {
        return;
    }
    if r.committed() {
        match p.step {
            MoveStep::Resuming if r.state == MoveStep::Committed => {
                r.state = MoveStep::Resuming;
                r.detail = p.detail;
                // Trying again: no longer failed.
                r.error = None;
            }
            MoveStep::Running | MoveStep::Done if !r.target_done => {
                r.target_done = true;
                r.arrived_at = Some(now);
                r.target_started = true;
                r.error = None;
                // "schedule not restored" and the like reach the row.
                r.detail = p.detail.clone();
                r.target_warning = p.detail;
                r.state = if r.source_done {
                    MoveStep::Done
                } else {
                    MoveStep::Running
                };
                let cmd = Command::MoveFinish {
                    move_id: r.id.clone(),
                };
                send(r, MoveSide::Source, cmd.clone(), now, out);
                if r.close_target {
                    // Seen running: the target closes its record.
                    send(r, MoveSide::Target, cmd, now, out);
                }
                out.push(MoveAction::Notify);
            }
            // Still running there after it was told to close: told again now and then.
            MoveStep::Running
                if r.target_done && r.close_target && due(r.target_sent_at, now, resend) =>
            {
                let cmd = Command::MoveFinish {
                    move_id: r.id.clone(),
                };
                send(r, MoveSide::Target, cmd, now, out);
            }
            // The copy owns the session now: a failed start is retried there, never handed back.
            MoveStep::Failed if !r.target_done => {
                r.error = Some(
                    p.error
                        .unwrap_or_else(|| format!("the session did not start on {}", r.to)),
                );
                if r.state == MoveStep::Resuming {
                    r.state = MoveStep::Committed;
                }
                r.detail = None;
                // The owner hears of it (it is retried, but may never work by itself).
                if due(r.stuck_notified_at, now, STUCK_REMIND) {
                    r.stuck_notified_at = Some(now);
                    out.push(MoveAction::Notify);
                }
            }
            _ => {}
        }
        return;
    }
    if aborting(r.state) {
        match p.step {
            MoveStep::Aborted => r.target_done = true,
            MoveStep::Failed => {}
            // A target back after the abort still holds its copy: tell it again.
            _ if due(r.target_sent_at, now, resend) => {
                send(r, MoveSide::Target, abort_command(r), now, out);
            }
            _ => {}
        }
        return;
    }
    if r.uploaded_at.is_none() {
        // It was never asked to unpack.
        return;
    }
    // The commits came neither over ssh nor from the git remote: the source is asked to put
    // them there, and its answer passed on, each again while the target still waits.
    if p.git_ask && target_progress(p.step) {
        match r.git_answer.clone() {
            Some(answer) if due(r.target_sent_at, now, resend) => {
                let cmd = Command::MoveGitPushed {
                    move_id: r.id.clone(),
                    answer,
                };
                send(r, MoveSide::Target, cmd, now, out);
            }
            None if due(r.git_asked_at, now, resend) => {
                r.git_asked_at = Some(now);
                let cmd = Command::MoveGitPush {
                    move_id: r.id.clone(),
                };
                send(r, MoveSide::Source, cmd, now, out);
            }
            _ => {}
        }
    }
    match p.step {
        s if target_progress(s) => {
            r.state = s;
            r.detail = p.detail;
        }
        MoveStep::Prepared => {
            // The commit point: persisted (by the caller) before any action runs.
            r.state = MoveStep::Committed;
            r.committed_at = Some(now);
            r.detail = None;
            r.error = None;
            out.push(MoveAction::SwitchHolder {
                session_id: r.session_id.clone(),
                to: r.to.clone(),
            });
            if let Some(pack) = &r.pack {
                out.push(MoveAction::DeletePack(pack.upload_id.clone()));
            }
            let cmd = Command::MoveGo {
                move_id: r.id.clone(),
            };
            send(r, MoveSide::Target, cmd, now, out);
        }
        MoveStep::Failed | MoveStep::Aborted => {
            let error = p
                .error
                .unwrap_or_else(|| format!("machine {} could not take the session", r.to));
            let gone = p.step == MoveStep::Aborted;
            begin_abort(r, Some(error), (true, !gone), now, out);
            if gone {
                r.target_done = true;
            }
        }
        _ => {}
    }
}

fn tick(r: &mut MoveRecord, (now, resend): (SystemTime, Duration), out: &mut Vec<MoveAction>) {
    if r.ended() {
        return;
    }
    if r.state == MoveStep::Aborting {
        if due(r.source_sent_at, now, resend) {
            send(r, MoveSide::Source, abort_command(r), now, out);
        }
        return;
    }
    if r.state == MoveStep::Checking {
        // Each side has its own deadline, from when it was first asked.
        let source = r.awaits_survey();
        let (machine, asked, sent) = if source {
            (r.from.clone(), r.created_at, r.source_sent_at)
        } else {
            (
                r.to.clone(),
                r.check_asked_at.unwrap_or(r.created_at),
                r.target_sent_at,
            )
        };
        if since(asked, now) > CHECK_TIMEOUT {
            let why = format!(
                "{machine} did not answer within {} s",
                CHECK_TIMEOUT.as_secs()
            );
            if source {
                not_checked(r, MoveSide::Source, &why);
                ask_target(r, now, out);
            } else {
                r.checked = true;
                not_checked(r, MoveSide::Target, &why);
                after_check(r, now, out);
            }
        } else if due(sent, now, resend.min(CHECK_RESEND)) {
            let (to, cmd) = r.first_command();
            send(r, to, cmd, now, out);
        }
        return;
    }
    if r.committed() {
        // No deadline back to the source after the commit.
        if !r.target_done {
            // Go is idempotent: a target that started the job reports it running again.
            if due(r.target_sent_at, now, resend) {
                let cmd = Command::MoveGo {
                    move_id: r.id.clone(),
                };
                send(r, MoveSide::Target, cmd, now, out);
            }
            // Still failing (no report since): reminded, not more often than every 30 min.
            if r.error.is_some()
                && r.stuck_notified_at.is_some()
                && due(r.stuck_notified_at, now, STUCK_REMIND)
            {
                r.stuck_notified_at = Some(now);
                out.push(MoveAction::Notify);
            }
        } else if !r.source_done && due(r.source_sent_at, now, resend) {
            let cmd = Command::MoveFinish {
                move_id: r.id.clone(),
            };
            send(r, MoveSide::Source, cmd, now, out);
        }
        return;
    }
    if pre_upload(r.state) {
        // The source never said it began: it may have missed the command.
        if r.state == MoveStep::Requested && due(r.source_sent_at, now, resend) {
            send(r, MoveSide::Source, r.start_command(), now, out);
        }
        return;
    }
    let Some(uploaded) = r.uploaded_at else {
        return;
    };
    // Not heard from since a restart: taken as just seen.
    let seen = *r.target_seen_at.get_or_insert(now);
    // Heard from only says its agent is alive: an unpack that changed nothing for a while is
    // hung (git runs there without timeouts), and nothing goes on for ever.
    let stalled = r.state == MoveStep::Unpacking && since(r.updated_at, now) > UNPACK_STALL;
    let progressing = target_progress(r.state)
        && since(seen, now) <= PROGRESS_FRESH
        && !stalled
        && since(uploaded, now) <= PREPARE_CAP;
    if since(uploaded, now) > PREPARE_TIMEOUT && !progressing {
        let error = format!(
            "machine {} did not get the session ready within {} minutes",
            r.to,
            PREPARE_TIMEOUT.as_secs() / 60
        );
        begin_abort(r, Some(error), (true, true), now, out);
        return;
    }
    if r.state == MoveStep::Uploaded && due(r.target_sent_at, now, resend) {
        if let Some(pack) = r.pack.clone() {
            let cmd = r.unpack_command(pack);
            send(r, MoveSide::Target, cmd, now, out);
        }
    }
}

/// `moves.json`: every move not yet forgotten, written atomically on each change.
pub struct MoveStore {
    path: Option<PathBuf>,
    moves: BTreeMap<String, MoveRecord>,
}

impl MoveStore {
    /// The store under `fleet_dir` (`None`: kept in memory only).
    pub fn open(fleet_dir: Option<&Path>) -> MoveStore {
        let path = fleet_dir.map(|d| d.join(MOVES_FILE));
        let moves = path
            .as_deref()
            .and_then(|p| match std::fs::read(p) {
                Ok(b) => Some(b),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    tracing::warn!(error = %e, "could not read the fleet's moves");
                    None
                }
            })
            .and_then(|b| match serde_json::from_slice(&b) {
                Ok(m) => Some(m),
                Err(e) => {
                    tracing::warn!(error = %e, "the fleet's moves file is unreadable");
                    None
                }
            })
            .unwrap_or_default();
        let mut store = MoveStore { path, moves };
        store.prune(SystemTime::now());
        store
    }

    pub fn get(&self, id: &str) -> Option<&MoveRecord> {
        self.moves.get(id)
    }

    /// The moves of `session_id`, oldest first.
    pub fn by_session(&self, session_id: &str) -> Vec<&MoveRecord> {
        let mut v: Vec<&MoveRecord> = self
            .moves
            .values()
            .filter(|r| r.session_id == session_id)
            .collect();
        v.sort_by_key(|r| r.created_at);
        v
    }

    /// Why a new move of `session_id` to `to` is refused, if it is: one of the session's moves is
    /// under way, or `to` is the source of a committed move of it that has not cleaned up yet
    /// (its stopped job is still there: the session would be stopped or removed again).
    pub fn refuse_new(&self, session_id: &str, to: &str) -> Option<String> {
        let moves: Vec<&MoveRecord> = self
            .by_session(session_id)
            .into_iter()
            .filter(|r| !r.check_only)
            .collect();
        if let Some(busy) = moves.iter().find(|r| r.in_progress()) {
            return Some(format!("the session is already being moved to {}", busy.to));
        }
        moves
            .iter()
            .find(|r| r.committed() && (!r.source_done || r.kept) && r.from == to)
            .map(|r| {
                if r.kept {
                    format!(
                        "machine {to} still has the session's old copy from its last move away \
                         (its cleanup gave up); remove it there first"
                    )
                } else {
                    format!(
                        "machine {to} has not cleaned up after the session's last move away \
                         from it (it may be offline); move it there once it has"
                    )
                }
            })
    }

    /// The moves whose old copy `machine` kept and its report (listing `listed`) no longer has.
    pub fn kept_from(&self, machine: &str, listed: &[String]) -> Vec<String> {
        self.moves
            .values()
            .filter(|r| r.kept && r.from == machine && !listed.contains(&r.id))
            .map(|r| r.id.clone())
            .collect()
    }

    /// Whether a session is on its way to or from `machine`.
    pub fn moving(&self, machine: &str) -> bool {
        (self.moves.values()).any(|r| r.in_progress() && (r.from == machine || r.to == machine))
    }

    /// Machine `old` is `new` now, in every record. Written each time, so a run after one that
    /// couldn't write does.
    pub fn rename_machine(&mut self, old: &str, new: &str) -> anyhow::Result<()> {
        for r in self.moves.values_mut() {
            let names = [&mut r.from, &mut r.to].into_iter();
            for name in names.chain(&mut r.not_checked).filter(|n| *n == old) {
                *name = new.to_owned();
            }
        }
        self.write(self.moves.clone())
    }

    /// Moves not yet ended.
    pub fn active(&self) -> Vec<&MoveRecord> {
        self.moves.values().filter(|r| !r.ended()).collect()
    }

    /// Record `rec`, written to disk before it counts: on an error the store is unchanged.
    pub fn put(&mut self, rec: MoveRecord) -> anyhow::Result<()> {
        let now = SystemTime::now();
        let mut next = self.moves.clone();
        next.insert(rec.id.clone(), rec);
        retain(&mut next, now);
        self.write(next)
    }

    fn write(&mut self, next: BTreeMap<String, MoveRecord>) -> anyhow::Result<()> {
        if let Some(path) = &self.path {
            if let Some(dir) = path.parent() {
                crate::fleet::tls::create_private_dir(dir)?;
            }
            crate::fsutil::atomic_write(path, &serde_json::to_vec_pretty(&next)?, 0o600)?;
        }
        self.moves = next;
        Ok(())
    }

    fn prune(&mut self, now: SystemTime) {
        retain(&mut self.moves, now);
    }

    /// Keep `rec` in memory only (it differs from the record on disk in nothing written).
    fn hold(&mut self, rec: MoveRecord) {
        self.moves.insert(rec.id.clone(), rec);
    }

    /// What session rows show of the moves at `now`: who holds a moved session (the target of
    /// its last committed move), where it came from, and its newest move while that is under
    /// way, or for [`SHOW_FAILED`] after it ended (or its target took over) with an error or a
    /// warning.
    pub fn overlay(&self, now: SystemTime) -> HashMap<String, MoveOverlay> {
        let mut out: HashMap<String, MoveOverlay> = HashMap::new();
        // A dry run's check is never a session's move.
        let mut recs: Vec<&MoveRecord> = self.moves.values().filter(|r| !r.check_only).collect();
        recs.sort_by_key(|r| (r.committed_at, r.created_at));
        for r in recs.iter().filter(|r| r.committed()) {
            let o = out.entry(r.session_id.clone()).or_default();
            o.holder = Some(r.to.clone());
            o.moved_from = Some(r.from.clone());
            o.arrival = r.arrival(now);
        }
        let mut newest: HashMap<&str, &MoveRecord> = HashMap::new();
        for r in &recs {
            let n = newest.entry(r.session_id.as_str()).or_insert(r);
            if r.created_at > n.created_at {
                *n = r;
            }
        }
        for (sid, r) in newest {
            // Over (or past the target's part): an error or a warning stays a while.
            let noted_lately = !r.in_progress()
                && (r.error.is_some() || r.detail.is_some())
                && since(r.updated_at, now) < SHOW_FAILED;
            if r.in_progress() || noted_lately {
                out.entry(sid.to_owned()).or_default().moving = Some(r.moving());
            }
        }
        out
    }
}

/// Ended moves whose source never confirmed its part (aborted while it was away) are kept this
/// long, so the source is told to abort when it returns.
pub const KEEP_UNCONFIRMED: Duration = Duration::from_secs(30 * 24 * 3600);

/// Forget the moves [`keep`] lets go of at `now`, except a session's newest committed move
/// while an old copy of it is kept anywhere: that move names the session's holder, and with it
/// gone an older one would name a machine the session left.
fn retain(moves: &mut BTreeMap<String, MoveRecord>, now: SystemTime) {
    let mut newest: HashMap<&str, &MoveRecord> = HashMap::new();
    for r in moves.values().filter(|r| r.committed() && !r.check_only) {
        let n = newest.entry(r.session_id.as_str()).or_insert(r);
        if (r.committed_at, r.created_at) > (n.committed_at, n.created_at) {
            *n = r;
        }
    }
    let held: std::collections::HashSet<String> = moves
        .values()
        .filter(|r| r.kept)
        .filter_map(|r| newest.get(r.session_id.as_str()).map(|n| n.id.clone()))
        .collect();
    moves.retain(|id, r| keep(r, now) || held.contains(id));
}

fn keep(r: &MoveRecord, now: SystemTime) -> bool {
    let age = since(r.updated_at, now);
    !r.ended() || r.kept || age < KEEP_ENDED || (!r.source_done && age < KEEP_UNCONFIRMED)
}

/// Held by the one waiting for a move's check (see [`FleetState::wait_check`]) until its answer
/// is out: dropped while the move is still checking, it aborts it.
pub(crate) struct CheckGuard {
    state: Arc<FleetState>,
    id: String,
}

impl CheckGuard {
    /// Tell the move its caller is gone (one [`MoveEvent::CallerGone`], retried once when it
    /// could not be recorded): the record as it then is.
    fn caller_gone(&self) -> Option<MoveRecord> {
        let mut rec = self.state.move_event(&self.id, MoveEvent::CallerGone)?;
        if rec.state == MoveStep::Checking {
            // Held back (the store could not write it): once more.
            rec = self.state.move_event(&self.id, MoveEvent::CallerGone)?;
            if rec.state == MoveStep::Checking {
                tracing::error!(move_id = %self.id, "fleet move: its caller went away while checking, and its abort could not be recorded; the move may start later without its caller hearing of it");
            }
        }
        Some(rec)
    }
}

impl Drop for CheckGuard {
    fn drop(&mut self) {
        // A move still checking is aborted (its step change is logged); any other goes on.
        self.caller_gone();
    }
}

/// The event a check's answer (`side`'s, from `machine`) makes: what it found, else why not.
fn check_answer(side: MoveSide, machine: &str, res: CommandResult) -> MoveEvent {
    if !res.ok {
        tracing::info!(machine = %machine, error = %res.error.as_deref().unwrap_or(""), "fleet move: an agent refused the check");
    }
    match side {
        MoveSide::Source => MoveEvent::Surveyed(if res.ok {
            res.move_survey.ok_or(CheckMiss::Unsupported)
        } else {
            Err(CheckMiss::Refused)
        }),
        _ => MoveEvent::Checked(if res.ok {
            res.move_check.ok_or(CheckMiss::Unsupported)
        } else {
            Err(CheckMiss::Refused)
        }),
    }
}

/// A new move id: `m` and sixteen lowercase hex digits.
pub fn new_move_id() -> String {
    format!("m{}", crate::util::random_hex(8))
}

// The driver: reports and ticks in, actions out.

impl FleetState {
    pub(super) fn moves(&self) -> MutexGuard<'_, MoveStore> {
        self.moves.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a new move (refused when the session already has one under way) and send its
    /// first command. `Err` says why not.
    pub(super) fn begin_move(self: &Arc<Self>, rec: MoveRecord) -> Result<(), String> {
        let rec = {
            let mut store = self.moves();
            if let Some(why) = store.refuse_new(&rec.session_id, &rec.to) {
                return Err(why);
            }
            let mut rec = rec;
            if !rec.ended() {
                match rec.first_command().0 {
                    MoveSide::Source => rec.source_sent_at = Some(rec.created_at),
                    _ => rec.target_sent_at = Some(rec.created_at),
                }
            }
            store
                .put(rec.clone())
                .map_err(|e| format!("could not record the move: {e:#}"))?;
            self.registry().set_moves(store.overlay(SystemTime::now()));
            rec
        };
        self.bump();
        if rec.ended() {
            // Ended before it began (a dry run refused at once): nobody is asked anything.
            return Ok(());
        }
        let (side, first) = rec.first_command();
        let machine = if side == MoveSide::Source {
            &rec.from
        } else {
            &rec.to
        };
        let sent = self
            .send_move_command(&rec.id, machine, first)
            .map_err(|e| e.to_string());
        if let Err(e) = sent {
            let mut failed = rec;
            failed.state = MoveStep::Failed;
            failed.error = Some(e.clone());
            failed.updated_at = SystemTime::now();
            let mut store = self.moves();
            if store.put(failed).is_ok() {
                self.registry().set_moves(store.overlay(SystemTime::now()));
            }
            drop(store);
            self.bump();
            return Err(e);
        }
        tracing::info!(move_id = %rec.id, from = %rec.from, to = %rec.to, check = rec.check, "fleet move: started");
        Ok(())
    }

    /// Wait for move `id`'s check to be over (each side answered, or its deadline passed):
    /// ticked meanwhile, so a deadline counts to the second. An error for an unknown move, or
    /// one still checking past both sides' deadlines (its record could not be written).
    ///
    /// The one waiting is the one the check answers (a session moving itself, a dry run): when
    /// this wait is dropped (its caller went away) or gives up, a move still checking is
    /// aborted, so it never goes on without its caller hearing of it.
    ///
    /// The guard comes back with the record: hold it until the answer is out, so a caller gone
    /// before then still aborts a move that is checking. Once the check passed and the source
    /// was told to start, it is too late: the answer (or the session's wind-down message) says
    /// the move is on.
    pub(super) async fn wait_check(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<(MoveRecord, CheckGuard), String> {
        self.wait_check_within(id, CHECK_WAIT).await
    }

    /// [`Self::wait_check`], giving up after `within`.
    pub(super) async fn wait_check_within(
        self: &Arc<Self>,
        id: &str,
        within: Duration,
    ) -> Result<(MoveRecord, CheckGuard), String> {
        let guard = CheckGuard {
            state: self.clone(),
            id: id.to_owned(),
        };
        let mut last_tick = Instant::now();
        let deadline = Instant::now() + within;
        loop {
            let rec = self
                .moves()
                .get(id)
                .cloned()
                .ok_or_else(|| "the move is gone".to_owned())?;
            if rec.state != MoveStep::Checking {
                return Ok((rec, guard));
            }
            if Instant::now() >= deadline {
                // Decided under the store lock: a check that ended meanwhile is its answer.
                if let Some(rec) = guard.caller_gone() {
                    if !matches!(rec.state, MoveStep::Checking | MoveStep::Aborted) {
                        return Ok((rec, guard));
                    }
                }
                return Err(format!(
                    "the move's check did not end within {} s (the fleet server could not record \
                     it)",
                    within.as_secs()
                ));
            }
            if last_tick.elapsed() >= Duration::from_secs(1) {
                last_tick = Instant::now();
                self.move_event(id, MoveEvent::Tick);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Advance move `id` by `ev`: the record is persisted (and session rows updated) before any
    /// action runs. `None` for an unknown move.
    pub(super) fn move_event(self: &Arc<Self>, id: &str, ev: MoveEvent) -> Option<MoveRecord> {
        let (rec, actions, changed) = {
            let mut store = self.moves();
            let old = store.get(id)?.clone();
            let resend = self.settings.move_timing.resend;
            let (new, actions) = advance_every(&old, ev, SystemTime::now(), resend);
            if new.durable() == old.durable() {
                // Only when the target was last heard from changed: kept, not written.
                if new != old {
                    store.hold(new.clone());
                }
                (new, actions, false)
            } else {
                if let Err(e) = store.put(new.clone()) {
                    // Nothing happens that the record doesn't say: above all no commit.
                    tracing::warn!(move_id = %id, error = %format!("{e:#}"), "fleet move: could not record a step; held back");
                    return Some(old);
                }
                if new.state != old.state {
                    tracing::info!(move_id = %id, step = %step_word(new.state), "fleet move");
                }
                self.registry().set_moves(store.overlay(SystemTime::now()));
                (new, actions, true)
            }
        };
        if changed {
            self.bump();
        }
        self.run_move_actions(&rec, actions);
        Some(rec)
    }

    fn run_move_actions(self: &Arc<Self>, rec: &MoveRecord, actions: Vec<MoveAction>) {
        for a in actions {
            match a {
                MoveAction::Send { machine, command } => {
                    if let Err(e) = self.send_move_command(&rec.id, &machine, command) {
                        // A tick sends it again while it matters.
                        tracing::info!(move_id = %rec.id, error = %e, "fleet move: command not sent");
                    }
                }
                MoveAction::DeletePack(upload) => {
                    if let Some(u) = &self.uploads {
                        let owner = format!("machine:{}", rec.from);
                        let _ = u.delete(&owner, &upload, Instant::now());
                    }
                }
                // Already in force: the committed record names the holder, and session rows
                // were updated from it before the actions ran.
                MoveAction::SwitchHolder { .. } => {}
                MoveAction::Notify => {
                    let state = self.clone();
                    let rec = rec.clone();
                    tokio::spawn(async move { super::push::moved(&state, &rec).await });
                }
            }
        }
    }

    /// Queue a move command; an agent's refusal of it counts as that side failing.
    fn send_move_command(
        self: &Arc<Self>,
        move_id: &str,
        machine: &str,
        command: Command,
    ) -> Result<(), super::registry::EnqueueError> {
        let side = match command {
            Command::MoveStart { .. } => Some(MoveSide::Source),
            Command::MoveUnpack { .. } | Command::MoveGo { .. } => Some(MoveSide::Target),
            _ => None,
        };
        let check = match command {
            Command::MoveSurvey { .. } => Some(MoveSide::Source),
            Command::MoveCheck { .. } => Some(MoveSide::Target),
            _ => None,
        };
        let (cid, rx) = self.registry().enqueue(machine, command, Instant::now())?;
        let weak: Weak<FleetState> = Arc::downgrade(self);
        let move_id = move_id.to_owned();
        let machine = machine.to_owned();
        tokio::spawn(async move {
            let answer = tokio::time::timeout(ANSWER_WAIT, rx).await;
            let Some(state) = weak.upgrade() else { return };
            if let (Some(side), Ok(Ok(res))) = (check, &answer) {
                state.move_event(&move_id, check_answer(side, &machine, res.clone()));
                return;
            }
            match answer {
                Ok(Ok(CommandResult {
                    ok: false, error, ..
                })) => {
                    let error =
                        error.unwrap_or_else(|| format!("machine {machine} refused the move"));
                    tracing::info!(move_id = %move_id, machine = %machine, "fleet move: an agent refused a step");
                    let Some(side) = side else { return };
                    let Some(rec) = state.moves().get(&move_id).cloned() else {
                        return;
                    };
                    let p = MoveProgress {
                        move_id: move_id.clone(),
                        session_id: rec.session_id,
                        side,
                        step: MoveStep::Failed,
                        detail: None,
                        error: Some(error),
                        pack: None,
                        skipped: Vec::new(),
                        started_job: side == MoveSide::Target && rec.target_started,
                        kept: false,
                        git_ask: false,
                        git_pushed: None,
                    };
                    let ev = match side {
                        MoveSide::Source => MoveEvent::SourceReport(p),
                        MoveSide::Target => MoveEvent::TargetReport(p),
                        MoveSide::Unknown => return,
                    };
                    state.move_event(&move_id, ev);
                }
                Ok(_) => {}
                Err(_) => {
                    state.registry().cancel(&cid);
                }
            }
        });
        Ok(())
    }

    /// Feed `machine`'s report of its moves to their records. A side reports only its own
    /// end of a move; a source's `uploaded` counts only with a pack the server holds complete
    /// for that move.
    pub(super) fn feed_moves(self: &Arc<Self>, machine: &str, moves: Vec<MoveProgress>) {
        let listed: Vec<String> = moves.iter().map(|p| p.move_id.clone()).collect();
        for mut p in moves {
            let Some(rec) = self.moves().get(&p.move_id).cloned() else {
                continue;
            };
            // An agent told to abort a move it never heard of (its start was lost) keeps it as
            // aborted without knowing the session or its side: that is its side's done.
            if p.side == MoveSide::Unknown && p.step == MoveStep::Aborted {
                p.side = if rec.from == machine {
                    MoveSide::Source
                } else if rec.to == machine {
                    MoveSide::Target
                } else {
                    continue;
                };
                p.session_id = rec.session_id.clone();
            }
            if rec.session_id != p.session_id {
                continue;
            }
            let ev = match p.side {
                MoveSide::Source if rec.from == machine => {
                    p.pack = p.pack.and_then(|pack| self.complete_pack(&rec, &pack));
                    MoveEvent::SourceReport(p)
                }
                MoveSide::Target if rec.to == machine => MoveEvent::TargetReport(p),
                _ => continue,
            };
            self.move_event(&rec.id, ev);
        }
        // An old copy kept on this machine that its report no longer lists (its agent's state
        // was wiped, say): nothing there to remove any more.
        let gone = self.moves().kept_from(machine, &listed);
        for id in gone {
            self.move_event(&id, MoveEvent::KeptGone);
        }
    }

    /// Let go of the old copies kept on machines that left the fleet.
    pub(super) fn forget_kept_on_gone(self: &Arc<Self>) {
        let gone: Vec<String> = {
            let moves = self.moves();
            // Read with the moves held: a rename changes both at once.
            let Ok(live) = self.auth.active_names(super::auth::Role::Machine) else {
                return;
            };
            (moves.moves.values())
                .filter(|r| r.kept && !live.contains(&r.from))
                .map(|r| r.id.clone())
                .collect()
        };
        for id in gone {
            self.move_event(&id, MoveEvent::KeptGone);
        }
    }

    /// The pack `pack` names as the server holds it, when it is this move's and complete.
    fn complete_pack(&self, rec: &MoveRecord, pack: &PackRef) -> Option<PackRef> {
        let owner = format!("machine:{}", rec.from);
        let (move_id, st) = self
            .uploads
            .as_ref()?
            .pack_info(&owner, &pack.upload_id, Instant::now())
            .ok()?;
        (move_id.as_deref() == Some(rec.id.as_str()) && st.state == UploadState::Complete)
            .then_some(PackRef {
                upload_id: st.upload_id,
                size: st.size,
                sha256: st.sha256,
            })
    }

    /// Tick every active move now and then (deadlines, commands sent again). Needs a tokio
    /// runtime.
    pub fn start_move_ticks(self: &Arc<Self>) {
        // Checks are short: their resends and deadlines count to the second, whoever waits.
        let weak = Arc::downgrade(self);
        let every = check_tick(self.settings.move_timing.tick);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(state) = weak.upgrade() else { return };
                let ids: Vec<String> = state
                    .moves()
                    .active()
                    .iter()
                    .filter(|r| r.state == MoveStep::Checking)
                    .map(|r| r.id.clone())
                    .collect();
                for id in ids {
                    state.move_event(&id, MoveEvent::Tick);
                }
            }
        });
        let weak = Arc::downgrade(self);
        let every = self.settings.move_timing.tick;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(every).await;
                let Some(state) = weak.upgrade() else { return };
                let ids: Vec<String> = state
                    .moves()
                    .active()
                    .iter()
                    .map(|r| r.id.clone())
                    .collect();
                for id in ids {
                    state.move_event(&id, MoveEvent::Tick);
                }
                // A failed move's error leaves its row in time.
                let store = state.moves();
                let changed = {
                    let mut reg = state.registry();
                    let before = reg.version();
                    reg.set_moves(store.overlay(SystemTime::now()));
                    reg.version() != before
                };
                drop(store);
                if changed {
                    state.bump();
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn t0() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    fn rec() -> MoveRecord {
        let mut r = MoveRecord::new(
            "m0123456789abcdef".into(),
            "s1".into(),
            "laptop".into(),
            "mini-1".into(),
            false,
            "fix the bug".into(),
            Some("default".into()),
            Some("app".into()),
            None,
            t0(),
        );
        r.source_sent_at = Some(t0());
        r
    }

    fn pack() -> PackRef {
        PackRef {
            upload_id: "ab".repeat(16),
            size: 10,
            sha256: "cd".repeat(32),
        }
    }

    fn progress(side: MoveSide, step: MoveStep) -> MoveProgress {
        MoveProgress {
            move_id: "m0123456789abcdef".into(),
            session_id: "s1".into(),
            side,
            step,
            detail: None,
            error: None,
            pack: None,
            skipped: Vec::new(),
            started_job: false,
            kept: false,
            git_ask: false,
            git_pushed: None,
        }
    }

    fn src(step: MoveStep) -> MoveEvent {
        MoveEvent::SourceReport(progress(MoveSide::Source, step))
    }

    fn tgt(step: MoveStep) -> MoveEvent {
        MoveEvent::TargetReport(progress(MoveSide::Target, step))
    }

    fn uploaded_event() -> MoveEvent {
        let mut p = progress(MoveSide::Source, MoveStep::Uploaded);
        p.pack = Some(pack());
        MoveEvent::SourceReport(p)
    }

    /// The move with its pack uploaded at `t0`.
    fn uploaded() -> MoveRecord {
        let (r, _) = advance(&rec(), uploaded_event(), t0());
        assert_eq!(r.state, MoveStep::Uploaded);
        r
    }

    fn committed() -> MoveRecord {
        let (r, _) = advance(&uploaded(), tgt(MoveStep::Prepared), t0() + MIN);
        assert!(r.committed());
        r
    }

    fn sends(actions: &[MoveAction]) -> Vec<(String, &'static str)> {
        actions
            .iter()
            .filter_map(|a| match a {
                MoveAction::Send { machine, command } => Some((
                    machine.clone(),
                    match command {
                        Command::MoveStart { .. } => "start",
                        Command::MoveUnpack { .. } => "unpack",
                        Command::MoveGo { .. } => "go",
                        Command::MoveFinish { .. } => "finish",
                        Command::MoveAbort { .. } => "abort",
                        Command::MoveGitPush { .. } => "git push",
                        Command::MoveGitPushed { .. } => "git pushed",
                        _ => "other",
                    },
                )),
                _ => None,
            })
            .collect()
    }

    fn s(m: &str, c: &'static str) -> (String, &'static str) {
        (m.to_string(), c)
    }

    #[test]
    fn uploaded_sends_unpack_to_target() {
        let (r, a) = advance(&rec(), src(MoveStep::Packing), t0());
        assert_eq!(r.state, MoveStep::Packing);
        assert!(a.is_empty());
        // Without a pack (the server doesn't hold it complete) nothing moves on.
        let (same, a) = advance(&r, src(MoveStep::Uploaded), t0());
        assert_eq!(same.state, MoveStep::Packing);
        assert!(a.is_empty());
        let (r, a) = advance(&r, uploaded_event(), t0());
        assert_eq!(r.state, MoveStep::Uploaded);
        assert_eq!(r.detail, None);
        assert_eq!(r.uploaded_at, Some(t0()));
        assert_eq!(r.pack, Some(pack()));
        let [MoveAction::Send { machine, command }] = a.as_slice() else {
            panic!("{a:?}")
        };
        assert_eq!(machine, "mini-1");
        assert_eq!(
            *command,
            Command::MoveUnpack {
                move_id: r.id.clone(),
                session_id: "s1".into(),
                from: "laptop".into(),
                pack: pack(),
                name: "fix the bug".into(),
                model: None,
                profile: Some("default".into()),
                repo: Some("app".into()),
                clone: None,
            }
        );
        // Reported again: sent once.
        let (_, a) = advance(&r, uploaded_event(), t0() + MIN);
        assert!(a.is_empty());
    }

    #[test]
    fn a_target_without_the_commits_has_the_source_put_them_on_the_remote() {
        use crate::fleet::proto::GitRemote;
        let asking = |at: SystemTime, r: &MoveRecord| {
            let mut p = progress(MoveSide::Target, MoveStep::Unpacking);
            p.git_ask = true;
            advance(r, MoveEvent::TargetReport(p), at)
        };
        // The target asks: the source is told to push, once until the resend is due.
        let (r, a) = asking(t0() + MIN, &uploaded());
        assert_eq!(sends(&a), vec![s("laptop", "git push")]);
        assert_eq!(r.git_asked_at, Some(t0() + MIN));
        let (r, a) = asking(t0() + MIN + Duration::from_secs(5), &r);
        assert!(sends(&a).is_empty(), "{a:?}");
        let (r, a) = asking(t0() + MIN + RESEND_EVERY, &r);
        assert_eq!(sends(&a), vec![s("laptop", "git push")]);
        // The source's answer goes to the target, once; again only while it still waits.
        let answer = GitPushed {
            how: GitRemote::Pushed,
            note: None,
        };
        let mut p = progress(MoveSide::Source, MoveStep::Uploaded);
        p.git_pushed = Some(answer.clone());
        let at = t0() + 3 * MIN + RESEND_EVERY;
        let (r, a) = advance(&r, MoveEvent::SourceReport(p.clone()), at);
        assert_eq!(sends(&a), vec![s("mini-1", "git pushed")]);
        assert_eq!(r.git_answer, Some(answer));
        let (r, a) = advance(&r, MoveEvent::SourceReport(p), at + MIN);
        assert!(sends(&a).is_empty(), "{a:?}");
        let (_, a) = asking(at + MIN + RESEND_EVERY, &r);
        assert_eq!(sends(&a), vec![s("mini-1", "git pushed")]);
        // An answer nobody asked for goes nowhere.
        let mut p = progress(MoveSide::Source, MoveStep::Uploaded);
        p.git_pushed = Some(GitPushed {
            how: GitRemote::Failed,
            note: None,
        });
        let (r, a) = advance(&uploaded(), MoveEvent::SourceReport(p), t0() + MIN);
        assert!(sends(&a).is_empty() && r.git_answer.is_none(), "{a:?}");
    }

    #[test]
    fn prepared_commits_before_go() {
        let (r, a) = advance(&uploaded(), tgt(MoveStep::Unpacking), t0() + MIN);
        assert_eq!(r.state, MoveStep::Unpacking);
        assert!(a.is_empty());
        let (r, a) = advance(&r, tgt(MoveStep::Prepared), t0() + 2 * MIN);
        assert_eq!(r.state, MoveStep::Committed);
        assert_eq!(r.committed_at, Some(t0() + 2 * MIN));
        assert_eq!(
            a,
            vec![
                MoveAction::SwitchHolder {
                    session_id: "s1".into(),
                    to: "mini-1".into()
                },
                MoveAction::DeletePack(pack().upload_id),
                MoveAction::Send {
                    machine: "mini-1".into(),
                    command: Command::MoveGo {
                        move_id: r.id.clone()
                    }
                },
            ]
        );
        // Reported again: committed once.
        let (again, a) = advance(&r, tgt(MoveStep::Prepared), t0() + 3 * MIN);
        assert_eq!(again.committed_at, r.committed_at);
        assert!(a.is_empty());
    }

    #[test]
    fn prepared_before_upload_or_after_abort_never_commits() {
        let (r, a) = advance(&rec(), tgt(MoveStep::Prepared), t0());
        assert!(!r.committed());
        assert!(a.is_empty());
        let (r, _) = advance(&uploaded(), MoveEvent::AbortRequested, t0() + MIN);
        let (r, a) = advance(&r, tgt(MoveStep::Prepared), t0() + 2 * MIN);
        assert!(!r.committed());
        assert_eq!(r.state, MoveStep::Aborting);
        // It is told again that the move is off (it was told at the abort a minute ago).
        assert!(a.is_empty());
        let (_, a) = advance(&r, tgt(MoveStep::Prepared), t0() + 4 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "abort")]);
    }

    #[test]
    fn abort_before_commit_aborts_both_sides() {
        let (r, a) = advance(&uploaded(), MoveEvent::AbortRequested, t0() + MIN);
        assert_eq!(r.state, MoveStep::Aborting);
        assert_eq!(sends(&a), vec![s("laptop", "abort"), s("mini-1", "abort")]);
        assert!(a.contains(&MoveAction::DeletePack(pack().upload_id)));
        // The owner asked: no failure push.
        assert!(!a.contains(&MoveAction::Notify));
        let (r, a) = advance(&r, src(MoveStep::Aborted), t0() + 2 * MIN);
        assert_eq!(r.state, MoveStep::Aborted);
        assert!(r.source_done);
        assert!(a.is_empty());
        // Ended: a tick does nothing.
        let (_, a) = advance(&r, MoveEvent::Tick, t0() + 60 * MIN);
        assert!(a.is_empty());
    }

    #[test]
    fn abort_after_commit_refused() {
        let r = committed();
        assert_eq!(abort_refusal(&r).as_deref(), Some("already moved"));
        let (after, a) = advance(&r, MoveEvent::AbortRequested, t0() + 2 * MIN);
        assert_eq!(after, r);
        assert!(a.is_empty());
    }

    #[test]
    fn deadline_aborts_uncommitted_move() {
        let r = uploaded();
        // Before the deadline a tick only resends the unpack (the target said nothing yet).
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 3 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "unpack")]);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 16 * MIN);
        assert_eq!(r.state, MoveStep::Aborting);
        assert!(r.error.as_deref().unwrap().contains("15 minutes"));
        assert_eq!(sends(&a), vec![s("laptop", "abort"), s("mini-1", "abort")]);
        assert!(a.contains(&MoveAction::DeletePack(pack().upload_id)));
        assert!(a.contains(&MoveAction::Notify));
        // While aborting, ticks tell the source again until it confirms.
        let (_, a) = advance(&r, MoveEvent::Tick, t0() + 19 * MIN);
        assert_eq!(sends(&a), vec![s("laptop", "abort")]);
    }

    #[test]
    fn deadline_extended_while_target_cloning() {
        let mut p = progress(MoveSide::Target, MoveStep::Cloning);
        p.detail = Some("cloning 40%".into());
        let (r, _) = advance(
            &uploaded(),
            MoveEvent::TargetReport(p.clone()),
            t0() + 14 * MIN,
        );
        assert_eq!(r.state, MoveStep::Cloning);
        // The same progress again is not fresh progress.
        let (r, _) = advance(&r, MoveEvent::TargetReport(p.clone()), t0() + 15 * MIN);
        assert_eq!(r.updated_at, t0() + 14 * MIN);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 17 * MIN);
        assert_eq!(r.state, MoveStep::Cloning, "{a:?}");
        p.detail = Some("cloning 80%".into());
        let (r, _) = advance(&r, MoveEvent::TargetReport(p), t0() + 18 * MIN);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 22 * MIN);
        assert_eq!(r.state, MoveStep::Cloning, "{a:?}");
        // Stuck: no progress for over 5 minutes past the deadline.
        let (r, _) = advance(&r, MoveEvent::Tick, t0() + 24 * MIN);
        assert_eq!(r.state, MoveStep::Aborting);
    }

    #[test]
    fn a_running_target_keeps_its_detail() {
        let r = committed();
        let mut running = progress(MoveSide::Target, MoveStep::Running);
        running.started_job = true;
        running.detail = Some("schedule not restored".into());
        let (r, _) = advance(&r, MoveEvent::TargetReport(running), t0() + 3 * MIN);
        assert_eq!(r.state, MoveStep::Running);
        assert_eq!(r.detail.as_deref(), Some("schedule not restored"));
        assert_eq!(r.moving().step, MoveStep::Running);
    }

    #[test]
    fn source_offline_after_upload_still_completes() {
        let r = committed();
        let (r, a) = advance(&r, tgt(MoveStep::Resuming), t0() + 2 * MIN);
        assert_eq!(r.state, MoveStep::Resuming);
        assert!(a.is_empty());
        let mut running = progress(MoveSide::Target, MoveStep::Running);
        running.started_job = true;
        let (r, a) = advance(&r, MoveEvent::TargetReport(running), t0() + 3 * MIN);
        assert_eq!(r.state, MoveStep::Running);
        assert!(r.target_done);
        assert_eq!(sends(&a), vec![s("laptop", "finish")]);
        assert!(a.contains(&MoveAction::Notify));
        // The source is away: the finish goes again every couple of minutes, nothing else.
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 4 * MIN);
        assert!(a.is_empty());
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 60 * MIN);
        assert_eq!(sends(&a), vec![s("laptop", "finish")]);
        assert_eq!(r.state, MoveStep::Running);
        let (r, _) = advance(&r, src(MoveStep::CleaningUp), t0() + 61 * MIN);
        assert_eq!(r.state, MoveStep::CleaningUp);
        let (r, a) = advance(&r, src(MoveStep::Done), t0() + 62 * MIN);
        assert_eq!(r.state, MoveStep::Done);
        assert!(r.ended());
        assert!(a.is_empty());
    }

    #[test]
    fn a_target_that_closes_is_told_to_once_it_runs_and_again_while_it_does_not() {
        let mut r = committed();
        r.close_target = true;
        let mut running = progress(MoveSide::Target, MoveStep::Running);
        running.started_job = true;
        let (r, a) = advance(&r, MoveEvent::TargetReport(running.clone()), t0() + 3 * MIN);
        assert!(r.target_done);
        assert_eq!(
            sends(&a),
            vec![s("laptop", "finish"), s("mini-1", "finish")]
        );
        // Still reported running: told again, not more often than the resend.
        let (r, a) = advance(&r, MoveEvent::TargetReport(running.clone()), t0() + 4 * MIN);
        assert!(sends(&a).is_empty());
        let (r, a) = advance(&r, MoveEvent::TargetReport(running.clone()), t0() + 6 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "finish")]);
        // Closed: nothing more for it, whatever the source does.
        let (r, a) = advance(&r, tgt(MoveStep::Done), t0() + 9 * MIN);
        assert!(sends(&a).is_empty());
        let (r, _) = advance(&r, src(MoveStep::Done), t0() + 10 * MIN);
        assert_eq!(r.state, MoveStep::Done);
        let (_, a) = advance(&r, tgt(MoveStep::Done), t0() + 20 * MIN);
        assert!(sends(&a).is_empty());
        // An older target (no `move_close`) is never told.
        let (_, a) = advance(
            &committed(),
            MoveEvent::TargetReport(running),
            t0() + 3 * MIN,
        );
        assert_eq!(sends(&a), vec![s("laptop", "finish")]);
    }

    /// The move with its target running the session, the source told to clean up.
    fn running(detail: Option<&str>) -> MoveRecord {
        let mut p = progress(MoveSide::Target, MoveStep::Running);
        p.started_job = true;
        p.detail = detail.map(str::to_owned);
        let (r, _) = advance(&committed(), MoveEvent::TargetReport(p), t0() + 2 * MIN);
        assert_eq!(r.state, MoveStep::Running);
        r
    }

    #[test]
    fn cleanup_detail_reaches_the_record() {
        let r = running(None);
        let (r, _) = advance(&r, src(MoveStep::CleaningUp), t0() + 3 * MIN);
        assert_eq!(r.state, MoveStep::CleaningUp);
        assert_eq!((r.detail.as_deref(), r.error.as_deref()), (None, None));
        // Kept, or a failed try: a later report of the same step says why.
        let why = "the session's worktree changed after the move (new commits); remove it by hand";
        let mut kept = progress(MoveSide::Source, MoveStep::CleaningUp);
        kept.detail = Some(why.into());
        kept.error = Some(why.into());
        let (r, _) = advance(&r, MoveEvent::SourceReport(kept), t0() + 4 * MIN);
        assert_eq!(r.state, MoveStep::CleaningUp);
        assert_eq!(r.detail.as_deref(), Some(why));
        assert_eq!(r.error.as_deref(), Some(why));
        assert_eq!(r.moving().detail.as_deref(), Some(why));
        assert_eq!(r.updated_at, t0() + 4 * MIN);
        // The next try worked: its note goes, and done clears the error.
        let (r, _) = advance(&r, src(MoveStep::CleaningUp), t0() + 6 * MIN);
        assert_eq!((r.detail.as_deref(), r.error.as_deref()), (None, None));
        let mut failed = progress(MoveSide::Source, MoveStep::CleaningUp);
        failed.error = Some("cleaning up failed (tried again): disk full".into());
        failed.detail = failed.error.clone();
        let (r, _) = advance(&r, MoveEvent::SourceReport(failed), t0() + 7 * MIN);
        assert!(r
            .error
            .as_deref()
            .unwrap()
            .starts_with("cleaning up failed"));
        let (r, _) = advance(&r, src(MoveStep::Done), t0() + 8 * MIN);
        assert_eq!(r.state, MoveStep::Done);
        assert_eq!((r.detail.as_deref(), r.error.as_deref()), (None, None));
        // What the done source says it left stays on the record, after the target's warning.
        let mut left = progress(MoveSide::Source, MoveStep::Done);
        left.detail = Some("~/.example-state/ stays here, marked as moved to mini-1".into());
        let (r, _) = advance(
            &running(Some("schedule not restored")),
            MoveEvent::SourceReport(left),
            t0() + 9 * MIN,
        );
        assert_eq!(
            r.detail.as_deref(),
            Some("schedule not restored; ~/.example-state/ stays here, marked as moved to mini-1")
        );
    }

    #[test]
    fn target_warning_survives_source_done() {
        let r = running(Some("schedule not restored"));
        let (r, _) = advance(&r, src(MoveStep::CleaningUp), t0() + 3 * MIN);
        assert_eq!(r.detail.as_deref(), Some("schedule not restored"));
        // A cleanup note shows over it while it stands, then the warning is back.
        let mut kept = progress(MoveSide::Source, MoveStep::CleaningUp);
        kept.detail = Some("cleaning up failed (tried again): busy".into());
        let (r, _) = advance(&r, MoveEvent::SourceReport(kept), t0() + 4 * MIN);
        assert_eq!(
            r.detail.as_deref(),
            Some("cleaning up failed (tried again): busy")
        );
        let (r, _) = advance(&r, src(MoveStep::Done), t0() + 5 * MIN);
        assert_eq!(r.state, MoveStep::Done);
        assert_eq!(r.detail.as_deref(), Some("schedule not restored"));
        assert_eq!(r.moving().detail.as_deref(), Some("schedule not restored"));
        // The row keeps it a while after the move ended.
        let mut store = MoveStore::open(None);
        let now = SystemTime::now();
        let mut done = r.clone();
        done.updated_at = now;
        store.put(done).unwrap();
        let o = store.overlay(now + MIN);
        let moving = o["s1"].moving.as_ref().unwrap();
        assert_eq!(
            (moving.step, moving.detail.as_deref()),
            (MoveStep::Done, Some("schedule not restored"))
        );
        // Committed: the row stays (its holder), without the move.
        assert!(store.overlay(now + 31 * MIN)["s1"].moving.is_none());
        // Without a warning, a finished move leaves the row at once.
        let (plain, _) = advance(&running(None), src(MoveStep::Done), t0() + 3 * MIN);
        let mut plain = plain;
        plain.updated_at = now;
        store.put(plain).unwrap();
        assert!(store.overlay(now + MIN)["s1"].moving.is_none());
    }

    #[test]
    fn failed_go_after_commit_retries_not_source() {
        let r = committed();
        let mut failed = progress(MoveSide::Target, MoveStep::Failed);
        failed.error = Some("claude did not start".into());
        let (r, a) = advance(&r, MoveEvent::TargetReport(failed), t0() + 2 * MIN);
        assert_eq!(r.state, MoveStep::Committed);
        assert_eq!(r.error.as_deref(), Some("claude did not start"));
        assert_eq!(a, vec![MoveAction::Notify], "only the stuck push");
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 4 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "go")]);
        // A deadline never hands it back to the source.
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 90 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "go")]);
        assert_eq!(r.state, MoveStep::Committed);
        // A target that started the job is sent Go again too (it reports it running again)
        // until it says it runs it.
        let mut started = progress(MoveSide::Target, MoveStep::Failed);
        started.started_job = true;
        let (r, _) = advance(&r, MoveEvent::TargetReport(started), t0() + 91 * MIN);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 120 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "go")]);
        let (r, _) = advance(&r, tgt(MoveStep::Running), t0() + 121 * MIN);
        let (_, a) = advance(&r, MoveEvent::Tick, t0() + 125 * MIN);
        assert_eq!(sends(&a), vec![s("laptop", "finish")]);
    }

    #[test]
    fn a_failed_start_after_commit_pushes_once_then_every_30_min() {
        let notifies = |a: &[MoveAction]| a.iter().filter(|x| **x == MoveAction::Notify).count();
        let failed = || {
            let mut p = progress(MoveSide::Target, MoveStep::Failed);
            p.error = Some("claude did not start".into());
            MoveEvent::TargetReport(p)
        };
        let r = committed();
        let (r, a) = advance(&r, failed(), t0() + 2 * MIN);
        assert_eq!(notifies(&a), 1);
        assert_eq!(r.stuck_notified_at, Some(t0() + 2 * MIN));
        // The error (it may name folders) only with names on.
        let n = crate::fleet::server::push::move_notice(&r, false);
        assert_eq!(n.title, "Move stuck");
        assert_eq!(n.body, "could not start on mini-1");
        let n = crate::fleet::server::push::move_notice(&r, true);
        assert_eq!(n.body, "could not start on mini-1: claude did not start");
        // Failing again (each retry, each report) within 30 minutes: no more pushes.
        let (r, a) = advance(&r, failed(), t0() + 5 * MIN);
        assert_eq!(notifies(&a), 0);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 20 * MIN);
        assert_eq!(notifies(&a), 0);
        // Past 30 minutes still failing: once more, by a tick or a report.
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 33 * MIN);
        assert_eq!(notifies(&a), 1);
        let (r, a) = advance(&r, failed(), t0() + 40 * MIN);
        assert_eq!(notifies(&a), 0);
        let (r, a) = advance(&r, failed(), t0() + 64 * MIN);
        assert_eq!(notifies(&a), 1);
        // Trying again clears the error: no reminder while it resumes.
        let (r, _) = advance(&r, tgt(MoveStep::Resuming), t0() + 65 * MIN);
        assert_eq!(r.error, None);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 100 * MIN);
        assert_eq!(notifies(&a), 0);
        // Running at last: "Moved to".
        let (r, a) = advance(&r, tgt(MoveStep::Running), t0() + 101 * MIN);
        assert_eq!(notifies(&a), 1);
        assert_eq!(
            crate::fleet::server::push::move_notice(&r, false).title,
            "Moved to mini-1"
        );
        // A record written before this field reads without it.
        let mut v = serde_json::to_value(committed()).unwrap();
        v.as_object_mut().unwrap().remove("stuck_notified_at");
        let old: MoveRecord = serde_json::from_value(v).unwrap();
        assert_eq!(old.stuck_notified_at, None);
    }

    #[test]
    fn a_live_target_extends_the_prepare_deadline() {
        let mut p = progress(MoveSide::Target, MoveStep::Downloading);
        p.detail = Some("downloading 10% (20/200 MiB)".into());
        let (mut r, _) = advance(&uploaded(), MoveEvent::TargetReport(p.clone()), t0() + MIN);
        // Reporting the same line every few minutes (a slow download whose detail is
        // throttled, or a clone): it is alive, so the deadline waits.
        for m in [4, 8, 12, 16, 20, 24, 28] {
            (r, _) = advance(&r, MoveEvent::TargetReport(p.clone()), t0() + m * MIN);
            let (next, a) = advance(&r, MoveEvent::Tick, t0() + m * MIN + MIN / 2);
            assert_eq!(next.state, MoveStep::Downloading, "{m} min: {a:?}");
            r = next;
        }
        assert_eq!(
            r.updated_at,
            t0() + MIN,
            "the same line changes nothing written"
        );
        // Just seen is not written: the store keeps it in memory only.
        assert_eq!(
            r.durable(),
            MoveRecord {
                target_seen_at: None,
                ..r.clone()
            }
        );
        let json = serde_json::to_string(&r).unwrap();
        assert!(!json.contains("target_seen_at"), "{json}");
    }

    #[test]
    fn a_hung_unpack_on_a_live_target_is_cut_off() {
        // Unpacking says the same thing for long while its agent keeps reporting.
        let p = progress(MoveSide::Target, MoveStep::Unpacking);
        let (mut r, _) = advance(
            &uploaded(),
            MoveEvent::TargetReport(p.clone()),
            t0() + 2 * MIN,
        );
        for m in (4..=16).step_by(2) {
            (r, _) = advance(&r, MoveEvent::TargetReport(p.clone()), t0() + m * MIN);
            let (next, a) = advance(&r, MoveEvent::Tick, t0() + m * MIN);
            assert_eq!(next.state, MoveStep::Unpacking, "{m} min: {a:?}");
            r = next;
        }
        // Past the deadline and 15 minutes without a change: given up, alive or not.
        (r, _) = advance(&r, MoveEvent::TargetReport(p), t0() + 18 * MIN);
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 18 * MIN);
        assert_eq!(r.state, MoveStep::Aborting, "{a:?}");
        assert!(a.contains(&MoveAction::Notify));
    }

    #[test]
    fn a_move_is_given_up_two_hours_after_its_upload() {
        // A clone that keeps saying how long it has run, with its agent alive throughout.
        let mut r = uploaded();
        let mut m = 1;
        while m <= 120 {
            let mut p = progress(MoveSide::Target, MoveStep::Cloning);
            p.detail = Some(format!("cloning o/repo ({m}m)"));
            (r, _) = advance(&r, MoveEvent::TargetReport(p), t0() + m * MIN);
            let (next, a) = advance(&r, MoveEvent::Tick, t0() + m * MIN);
            assert_eq!(next.state, MoveStep::Cloning, "{m} min: {a:?}");
            r = next;
            m += 3;
        }
        let mut p = progress(MoveSide::Target, MoveStep::Cloning);
        p.detail = Some("cloning o/repo (121m)".into());
        (r, _) = advance(&r, MoveEvent::TargetReport(p), t0() + 121 * MIN);
        let (r, _) = advance(&r, MoveEvent::Tick, t0() + 121 * MIN);
        assert_eq!(r.state, MoveStep::Aborting);
    }

    #[test]
    fn a_silent_target_does_not() {
        let mut p = progress(MoveSide::Target, MoveStep::Cloning);
        p.detail = Some("cloning o/repo (2m)".into());
        let (r, _) = advance(&uploaded(), MoveEvent::TargetReport(p), t0() + 12 * MIN);
        let (r, _) = advance(&r, MoveEvent::Tick, t0() + 16 * MIN);
        assert_eq!(r.state, MoveStep::Cloning);
        // Silent for over 5 minutes past the deadline: given up.
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 17 * MIN + MIN / 2);
        assert_eq!(r.state, MoveStep::Aborting, "{a:?}");
        assert!(r.error.as_deref().unwrap().contains("15 minutes"));
        // A server restarted (nothing in memory) takes the target as just seen.
        let mut p = progress(MoveSide::Target, MoveStep::Cloning);
        p.detail = Some("cloning o/repo (2m)".into());
        let (mut r, _) = advance(&uploaded(), MoveEvent::TargetReport(p), t0() + 12 * MIN);
        r.target_seen_at = None;
        let (r, _) = advance(&r, MoveEvent::Tick, t0() + 20 * MIN);
        assert_eq!(r.state, MoveStep::Cloning);
        assert_eq!(r.target_seen_at, Some(t0() + 20 * MIN));
        let (r, _) = advance(&r, MoveEvent::Tick, t0() + 26 * MIN);
        assert_eq!(r.state, MoveStep::Aborting);
    }

    #[test]
    fn a_side_failing_before_commit_aborts_and_pushes() {
        let mut p = progress(MoveSide::Source, MoveStep::Failed);
        p.error = Some("the pack is too big".into());
        let (r, a) = advance(&rec(), MoveEvent::SourceReport(p), t0());
        assert_eq!(r.state, MoveStep::Aborting);
        assert_eq!(r.error.as_deref(), Some("the pack is too big"));
        assert_eq!(sends(&a), vec![s("laptop", "abort"), s("mini-1", "abort")]);
        assert!(a.contains(&MoveAction::Notify));
        // The abort says why, for the session's note.
        assert!(a.iter().all(|x| match x {
            MoveAction::Send {
                command: Command::MoveAbort { reason, .. },
                ..
            } => reason.as_deref() == Some("the pack is too big"),
            _ => true,
        }));
        // The source then says it failed too: the failure was pushed once already.
        let (failed, a) = advance(&r, src(MoveStep::Failed), t0() + MIN);
        assert_eq!(failed.state, MoveStep::Failed);
        assert!(!a.contains(&MoveAction::Notify), "{a:?}");
        // After an owner's abort (nothing pushed), a failure is pushed.
        let (asked, _) = advance(&rec(), MoveEvent::AbortRequested, t0());
        let (_, a) = advance(&asked, src(MoveStep::Failed), t0() + MIN);
        assert_eq!(a, vec![MoveAction::Notify]);
        let (r, _) = advance(&uploaded(), tgt(MoveStep::Failed), t0() + MIN);
        assert_eq!(r.state, MoveStep::Aborting);
        // The source aborting on its own (wind-down ran out) ends it at once.
        let (r, a) = advance(&rec(), src(MoveStep::Aborted), t0());
        assert_eq!(r.state, MoveStep::Aborted);
        assert_eq!(sends(&a), vec![s("mini-1", "abort")]);
    }

    #[test]
    fn a_missed_start_is_sent_again() {
        let (_, a) = advance(&rec(), MoveEvent::Tick, t0() + MIN);
        assert!(a.is_empty());
        let (r, a) = advance(&rec(), MoveEvent::Tick, t0() + 3 * MIN);
        assert_eq!(sends(&a), vec![s("laptop", "start")]);
        let (r, _) = advance(&r, src(MoveStep::WindingDown), t0() + 4 * MIN);
        let (_, a) = advance(&r, MoveEvent::Tick, t0() + 30 * MIN);
        assert!(a.is_empty());
    }

    #[test]
    fn target_started_is_sticky() {
        let r = committed();
        let mut started = progress(MoveSide::Target, MoveStep::Failed);
        started.started_job = true;
        let (r, _) = advance(&r, MoveEvent::TargetReport(started), t0() + 2 * MIN);
        let (r, _) = advance(&r, tgt(MoveStep::Failed), t0() + 3 * MIN);
        assert!(r.target_started);
        // Go goes again all the same (the target never starts it twice).
        let (_, a) = advance(&r, MoveEvent::Tick, t0() + 10 * MIN);
        assert_eq!(sends(&a), vec![s("mini-1", "go")]);
    }

    #[test]
    fn an_abort_while_the_source_is_away_ends_it_and_tells_the_source_on_return() {
        let (r, a) = advance(&uploaded(), MoveEvent::AbortSourceAway, t0() + MIN);
        assert_eq!(r.state, MoveStep::Aborted);
        assert!(r.ended());
        assert_eq!(r.detail.as_deref(), Some(SOURCE_AWAY_DETAIL));
        assert_eq!(sends(&a), vec![s("laptop", "abort"), s("mini-1", "abort")]);
        assert!(a.contains(&MoveAction::DeletePack(pack().upload_id)));
        // Ended: ticks don't chase it.
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + 30 * MIN);
        assert!(a.is_empty());
        // Back, still mid-move: told again.
        let (r, a) = advance(&r, src(MoveStep::Uploaded), t0() + 60 * MIN);
        assert_eq!(sends(&a), vec![s("laptop", "abort")]);
        let (r, _) = advance(&r, src(MoveStep::Aborted), t0() + 61 * MIN);
        assert_eq!(r.state, MoveStep::Aborted);
        assert!(r.source_done);
        assert_eq!(r.detail, None);
        // Not after a commit.
        let (c, a) = advance(&committed(), MoveEvent::AbortSourceAway, t0() + 2 * MIN);
        assert_eq!(c.state, MoveStep::Committed);
        assert!(a.is_empty());
    }

    #[test]
    fn a_running_move_blocks_nothing_and_the_source_is_finished_on_return() {
        let r = committed();
        assert!(r.in_progress());
        let (r, _) = advance(&r, tgt(MoveStep::Running), t0() + 2 * MIN);
        assert_eq!(r.state, MoveStep::Running);
        assert!(!r.ended());
        assert!(!r.in_progress(), "a new move of the session may start");
        // The source comes back hours later, still listing its side: finish goes at once.
        let (r, a) = advance(&r, src(MoveStep::Committed), t0() + 300 * MIN);
        assert_eq!(sends(&a), vec![s("laptop", "finish")]);
        let (_, a) = advance(&r, src(MoveStep::Committed), t0() + 301 * MIN);
        assert!(a.is_empty(), "paced");
    }

    #[test]
    fn a_failed_move_shows_its_error_on_the_row_for_a_while() {
        let mut store = MoveStore::open(None);
        let now = SystemTime::now();
        let mut r = rec();
        r.created_at = now;
        let mut p = progress(MoveSide::Source, MoveStep::Failed);
        p.error = Some("the pack is too big".into());
        let (r, _) = advance(&r, MoveEvent::SourceReport(p), now);
        let (r, _) = advance(&r, src(MoveStep::Aborted), now);
        assert_eq!(r.state, MoveStep::Aborted);
        store.put(r.clone()).unwrap();
        let o = store.overlay(now + MIN);
        let moving = o["s1"].moving.as_ref().unwrap();
        assert_eq!(moving.step, MoveStep::Aborted);
        assert_eq!(moving.error.as_deref(), Some("the pack is too big"));
        assert!(!store.overlay(now + 31 * MIN).contains_key("s1"));
        // An owner's abort (no error) leaves the row at once.
        let (quiet, _) = advance(&rec(), MoveEvent::AbortRequested, now);
        let (mut quiet, _) = advance(&quiet, src(MoveStep::Aborted), now);
        quiet.id = "m2222222222222222".into();
        quiet.session_id = "s3".into();
        store.put(quiet).unwrap();
        assert!(!store.overlay(now).contains_key("s3"));
        // A newer move of the session replaces it.
        let mut next = rec();
        next.id = "m3333333333333333".into();
        next.created_at = now + MIN;
        store.put(next).unwrap();
        let o = store.overlay(now + 2 * MIN);
        let moving = o["s1"].moving.as_ref().unwrap();
        assert_eq!(
            (moving.move_id.as_str(), moving.error.as_deref()),
            ("m3333333333333333", None)
        );
    }

    #[test]
    fn store_survives_reopen() {
        let d = tempfile::tempdir().unwrap();
        let mut store = MoveStore::open(Some(d.path()));
        assert!(store.active().is_empty());
        let now = SystemTime::now();
        let mut r = rec();
        r.created_at = now;
        r.updated_at = now;
        let (c, _) = advance(&r, uploaded_event(), now);
        let (c, _) = advance(&c, tgt(MoveStep::Prepared), now);
        store.put(c.clone()).unwrap();
        let mut old = rec();
        old.id = "m1111111111111111".into();
        old.session_id = "s2".into();
        old.state = MoveStep::Aborted;
        old.source_done = true;
        old.updated_at = now - KEEP_ENDED - MIN;
        store.moves.insert(old.id.clone(), old.clone());
        // Aborted while its source was away, never confirmed: kept up to a month.
        let mut away = old.clone();
        away.id = "m5555555555555555".into();
        away.source_done = false;
        store.moves.insert(away.id.clone(), away.clone());
        let mut gone = away.clone();
        gone.id = "m6666666666666666".into();
        gone.updated_at = now - KEEP_UNCONFIRMED - MIN;
        store.moves.insert(gone.id.clone(), gone.clone());
        store.put(c.clone()).unwrap();
        assert!(store.get(&old.id).is_none(), "ended over a week ago: gone");
        assert!(
            store.get(&away.id).is_some(),
            "the source still has to hear"
        );
        assert!(store.get(&gone.id).is_none(), "a month: gone all the same");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(d.path().join(MOVES_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let again = MoveStore::open(Some(d.path()));
        // All but when the target was last heard from (memory only).
        assert_eq!(again.get(&c.id), Some(&c.durable()));
        assert_eq!(again.by_session("s1").len(), 1);
        assert_eq!(again.active().len(), 1);
        let o = again.overlay(SystemTime::now());
        assert_eq!(o["s1"].holder.as_deref(), Some("mini-1"));
        assert_eq!(o["s1"].moved_from.as_deref(), Some("laptop"));
        assert_eq!(o["s1"].moving.as_ref().unwrap().step, MoveStep::Committed);
    }

    #[test]
    fn a_kept_old_copy_holds_the_record_until_it_is_gone() {
        let mut store = MoveStore::open(None);
        let r = running(None);
        let mut kept = progress(MoveSide::Source, MoveStep::Done);
        kept.kept = true;
        kept.detail = Some("the session's old copy here is kept: busy; remove it by hand".into());
        let (r, actions) = advance(&r, MoveEvent::SourceReport(kept.clone()), t0() + 3 * MIN);
        assert_eq!(r.state, MoveStep::Done);
        assert!(r.kept);
        // The owner hears of it once, not on every report after.
        assert!(
            actions.iter().any(|a| matches!(a, MoveAction::Notify)),
            "{actions:?}"
        );
        let n = crate::fleet::server::push::move_notice(&r, false);
        assert_eq!(
            (n.title.as_str(), n.event.as_str()),
            ("Old copy kept", "move_kept")
        );
        assert_eq!(
            n.body,
            "A session moved to mini-1, but its old copy stays on laptop: remove it there by hand"
        );
        let (r, again) = advance(&r, MoveEvent::SourceReport(kept), t0() + 4 * MIN);
        assert!(
            !again.iter().any(|a| matches!(a, MoveAction::Notify)),
            "{again:?}"
        );
        // Long past the time ended moves are forgotten: still held, its target still the
        // session's holder, and no move back to the old copy's machine.
        let late = t0() + KEEP_UNCONFIRMED + KEEP_ENDED;
        assert!(keep(&r, late));
        store.hold(r.clone());
        store.prune(late);
        assert_eq!(
            store
                .overlay(late)
                .get("s1")
                .and_then(|o| o.holder.as_deref()),
            Some("mini-1")
        );
        let why = store.refuse_new("s1", "laptop").unwrap();
        assert!(why.contains("still has the session's old copy"), "{why}");
        assert_eq!(store.refuse_new("s1", "mini-2"), None);
        // The source says the copy is gone: let go of, then forgotten in time.
        let mut gone = progress(MoveSide::Source, MoveStep::Done);
        gone.detail = Some("the session's old copy here was removed".into());
        let (r, actions) = advance(&r, MoveEvent::SourceReport(gone), t0() + 5 * MIN);
        assert!(!r.kept);
        assert!(!actions.iter().any(|a| matches!(a, MoveAction::Notify)));
        assert_eq!(
            r.detail.as_deref(),
            Some("the session's old copy here was removed")
        );
        assert!(!keep(&r, late));
        store.hold(r);
        assert_eq!(store.refuse_new("s1", "laptop"), None);
        store.prune(late);
        assert!(store.overlay(late).is_empty());
    }

    #[test]
    fn a_session_is_on_its_target_once_that_ran_it() {
        let mut store = MoveStore::open(None);
        let arrival = |store: &MoveStore, now| store.overlay(now)["s1"].arrival;
        let now = SystemTime::now();
        let (c, _) = advance(&rec(), uploaded_event(), now);
        let (c, _) = advance(&c, tgt(MoveStep::Prepared), now);
        store.put(c.clone()).unwrap();
        assert_eq!(arrival(&store, now + 60 * MIN), Arrival::Awaited);
        let (c, _) = advance(&c, tgt(MoveStep::Failed), now);
        store.put(c.clone()).unwrap();
        assert_eq!(arrival(&store, now + 60 * MIN), Arrival::Awaited);
        let (c, _) = advance(&c, tgt(MoveStep::Running), now);
        store.put(c.clone()).unwrap();
        assert_eq!(arrival(&store, now), Arrival::Arriving);
        assert_eq!(arrival(&store, now + ARRIVING), Arrival::Arrived);
        // The source's cleanup giving up later changes nothing of that.
        let mut kept = progress(MoveSide::Source, MoveStep::Done);
        kept.kept = true;
        let (c, _) = advance(&c, MoveEvent::SourceReport(kept), now + MIN);
        store.put(c.clone()).unwrap();
        assert_eq!(arrival(&store, now + MIN), Arrival::Arrived);
        // An older server's record says only that the target was done.
        let mut old = serde_json::to_value(&c).unwrap();
        old.as_object_mut().unwrap().remove("arrived_at");
        store.put(serde_json::from_value(old).unwrap()).unwrap();
        assert_eq!(arrival(&store, now), Arrival::Arrived);
    }

    #[test]
    fn a_kept_copy_never_hands_the_session_back_to_a_machine_it_left() {
        // laptop to mini-1, the copy on laptop kept; then mini-1 to mini-2.
        let mut store = MoveStore::open(None);
        let mut kept = progress(MoveSide::Source, MoveStep::Done);
        kept.kept = true;
        let (first, _) = advance(
            &running(None),
            MoveEvent::SourceReport(kept),
            t0() + 3 * MIN,
        );
        assert!(first.kept);
        store.hold(first.clone());
        let mut second = first.clone();
        second.id = "m7777777777777777".into();
        (second.from, second.to) = ("mini-1".into(), "mini-2".into());
        second.kept = false;
        second.created_at = t0() + 10 * MIN;
        second.committed_at = Some(t0() + 11 * MIN);
        second.updated_at = t0() + 12 * MIN;
        store.hold(second.clone());
        let holder =
            |store: &MoveStore, now| store.overlay(now).get("s1").and_then(|o| o.holder.clone());
        assert_eq!(holder(&store, t0()).as_deref(), Some("mini-2"));
        // Long after the second move ended: it stays while the first's copy is kept, so the
        // holder never goes back to mini-1.
        let late = t0() + KEEP_UNCONFIRMED + KEEP_ENDED;
        store.prune(late);
        assert!(store.get(&second.id).is_some());
        assert_eq!(holder(&store, late).as_deref(), Some("mini-2"));
        assert!(store.refuse_new("s1", "laptop").is_some());
        // The copy goes: both are forgotten in time.
        let (first, _) = advance(&first, MoveEvent::KeptGone, late);
        assert!(!first.kept);
        store.hold(first);
        store.prune(late + KEEP_ENDED + MIN);
        assert!(store.overlay(late + KEEP_ENDED + MIN).is_empty());
    }

    #[test]
    fn move_back_to_a_source_still_cleaning_up_is_refused() {
        let mut store = MoveStore::open(None);
        let (r, _) = advance(&running(None), src(MoveStep::CleaningUp), t0() + 3 * MIN);
        store.put(r.clone()).unwrap();
        // The target runs it: a move on elsewhere is fine, back to the source is not.
        assert_eq!(store.refuse_new("s1", "mini-2"), None);
        let why = store.refuse_new("s1", "laptop").unwrap();
        assert!(why.contains("laptop has not cleaned up"), "{why}");
        // Once the source is done, it may go back.
        let (done, _) = advance(&r, src(MoveStep::Done), t0() + 4 * MIN);
        store.put(done).unwrap();
        assert_eq!(store.refuse_new("s1", "laptop"), None);
        // A move under way refuses any other.
        let mut other = rec();
        other.id = "m4444444444444444".into();
        store.put(other).unwrap();
        assert!(store
            .refuse_new("s1", "mini-2")
            .unwrap()
            .contains("already being moved to mini-1"));
    }

    #[test]
    fn move_ids_are_valid() {
        let id = new_move_id();
        assert!(crate::fleet::proto::valid_move_id(&id), "{id}");
        assert_ne!(id, new_move_id());
    }

    // The check before the session is told anything.

    fn checking(survey_source: bool) -> MoveRecord {
        let mut r = rec();
        r.check = true;
        r.survey_source = survey_source;
        r.state = MoveStep::Checking;
        r
    }

    fn survey(findings: Vec<CheckFinding>) -> MoveSurvey {
        MoveSurvey {
            findings,
            branch: Some("feat".into()),
            ..MoveSurvey::default()
        }
    }

    fn block(text: &str) -> CheckFinding {
        CheckFinding::block(crate::fleet::proto::CheckKind::Disk, text)
    }

    fn note(text: &str) -> CheckFinding {
        CheckFinding::note(crate::fleet::proto::CheckKind::Destination, text)
    }

    #[test]
    fn the_commits_go_the_way_the_check_found_else_a_way_not_known() {
        let git_of = |r: &MoveRecord| match r.start_command() {
            Command::MoveStart { git, .. } => git,
            c => panic!("{c:?}"),
        };
        // An older end: no git (the bundle).
        let mut r = rec();
        assert_eq!(git_of(&r), None);
        let routes = |fetch, push| GitRoutes { fetch, push };
        // No check said: not known, whatever trust allows (the bundle goes too).
        for (fetch, push) in [(true, true), (false, true), (false, false)] {
            r.git = Some(routes(fetch, push));
            assert_eq!(git_of(&r).unwrap().way, GitWay::Unknown);
        }
        assert_eq!(git_of(&r).unwrap().repo, r.repo);
        // The check found the target can't fetch, the source can push: pushed.
        r.git = Some(routes(true, true));
        r.findings.push(note("a new worktree"));
        r.findings
            .push(CheckFinding::git_way(GitWay::Push, "git: laptop pushes"));
        assert_eq!(git_of(&r).unwrap().way, GitWay::Push);
        r.findings = vec![CheckFinding::git_way(GitWay::Pack, "git: in the pack")];
        assert_eq!(git_of(&r).unwrap().way, GitWay::Pack);
        // A way this build doesn't know is not known.
        r.findings = vec![CheckFinding::git_way(GitWay::Unknown, "git: ?")];
        assert_eq!(git_of(&r).unwrap().way, GitWay::Unknown);
        // The survey and the check are asked about the same routes.
        let Command::MoveSurvey { git, .. } = r.survey_command() else {
            panic!()
        };
        assert_eq!(git, Some(routes(true, true)));
        let Command::MoveCheck { git, .. } = r.check_command() else {
            panic!()
        };
        assert_eq!(git, Some(routes(true, true)));
    }

    #[test]
    fn a_move_without_a_check_starts_on_the_source() {
        let r = rec();
        let (side, cmd) = r.first_command();
        assert_eq!(side, MoveSide::Source);
        assert!(matches!(cmd, Command::MoveStart { .. }), "{cmd:?}");
    }

    #[test]
    fn a_passed_check_starts_the_wind_down() {
        let r = checking(true);
        let (side, cmd) = r.first_command();
        assert_eq!(side, MoveSide::Source);
        assert!(matches!(cmd, Command::MoveSurvey { .. }), "{cmd:?}");
        // The source's answer goes to the target with the check.
        let (r, a) = advance(&r, MoveEvent::Surveyed(Ok(survey(vec![]))), t0());
        assert_eq!(r.state, MoveStep::Checking);
        assert_eq!(sends(&a), [s("mini-1", "other")]);
        let MoveAction::Send {
            command: Command::MoveCheck { survey: sent, .. },
            ..
        } = &a[0]
        else {
            panic!("{a:?}")
        };
        assert_eq!(
            sent.as_ref().and_then(|s| s.branch.as_deref()),
            Some("feat")
        );
        // A second answer changes nothing.
        let (same, a) = advance(&r, MoveEvent::Surveyed(Ok(survey(vec![]))), t0());
        assert_eq!(same, r);
        assert!(a.is_empty());
        // The target finds nothing blocking: the source is told to start (wind down).
        let (r, a) = advance(
            &r,
            MoveEvent::Checked(Ok(vec![note("a new worktree")])),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Requested);
        assert_eq!(sends(&a), [s("laptop", "start")]);
        assert_eq!(r.findings, [note("a new worktree")]);
        // And the move goes on as before.
        let (r, _) = advance(&r, src(MoveStep::WindingDown), t0() + MIN);
        assert_eq!(r.state, MoveStep::WindingDown);
    }

    #[test]
    fn a_blocking_finding_fails_the_move_before_the_source_is_told() {
        // The source's own refusal: the target is never asked.
        let (r, a) = advance(
            &checking(true),
            MoveEvent::Surveyed(Ok(survey(vec![block("mid rebase")]))),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Failed);
        assert_eq!(
            r.error.as_deref(),
            Some("the move can't go ahead: mid rebase")
        );
        assert!(sends(&a).is_empty(), "{a:?}");
        assert!(a.contains(&MoveAction::Notify));
        assert!(r.ended() && r.source_done && r.target_done);

        // The target's: no start, no abort to anyone.
        let (r, _) = advance(
            &checking(true),
            MoveEvent::Surveyed(Ok(survey(vec![]))),
            t0(),
        );
        let (r, a) = advance(
            &r,
            MoveEvent::Checked(Ok(vec![note("a new worktree"), block("1 GiB free")])),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Failed);
        assert_eq!(
            r.error.as_deref(),
            Some("the move can't go ahead: 1 GiB free")
        );
        assert_eq!(a, vec![MoveAction::Notify]);
        // A late report or tick does nothing more.
        let (same, a) = advance(&r, MoveEvent::Tick, t0() + 10 * MIN);
        assert_eq!(same.state, MoveStep::Failed);
        assert!(a.is_empty());

        // A machine whose agent can't check moves is too old to move with: it blocks, naming
        // the machine, on either side.
        let (r, a) = advance(
            &checking(false),
            MoveEvent::Checked(Err(CheckMiss::Unsupported)),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Failed);
        assert_eq!(
            r.error.as_deref(),
            Some("the move can't go ahead: mini-1 needs a newer pooltime (update the fleet)")
        );
        assert_eq!(a, vec![MoveAction::Notify]);
        let (r, a) = advance(
            &checking(true),
            MoveEvent::Surveyed(Err(CheckMiss::Unsupported)),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Failed);
        assert_eq!(
            r.error.as_deref(),
            Some("the move can't go ahead: laptop needs a newer pooltime (update the fleet)")
        );
        assert!(sends(&a).is_empty(), "{a:?}");
        // An explicit refusal blocks, in plain words, on either side.
        let (r, a) = advance(
            &checking(false),
            MoveEvent::Checked(Err(CheckMiss::Refused)),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Failed);
        assert_eq!(
            r.error.as_deref(),
            Some(
                "the move can't go ahead: mini-1 refused to check the move (the fleet server's \
                 log says why)"
            )
        );
        assert_eq!(a, vec![MoveAction::Notify]);
        let (r, a) = advance(
            &checking(true),
            MoveEvent::Surveyed(Err(CheckMiss::Refused)),
            t0(),
        );
        assert_eq!(r.state, MoveStep::Failed);
        assert!(sends(&a).is_empty(), "the target is never asked: {a:?}");
    }

    #[test]
    fn each_side_has_its_own_deadline_and_no_answer_is_not_checked() {
        let r = checking(true);
        // Asked again while it waits (every 20 s at most), not given up before its time.
        assert!(
            CHECK_WAIT < Duration::from_secs(100),
            "well under a client's timeout"
        );
        let (r, a) = advance(&r, MoveEvent::Tick, t0() + CHECK_RESEND);
        assert_eq!(r.state, MoveStep::Checking);
        assert_eq!(sends(&a), [s("laptop", "other")]);
        // The source silent past its minute: not checked, and the target is asked (its own
        // minute starts now).
        let late = t0() + CHECK_TIMEOUT + MIN / 6;
        let (r, a) = advance(&r, MoveEvent::Tick, late);
        assert_eq!(r.state, MoveStep::Checking);
        assert_eq!(sends(&a), [s("mini-1", "other")]);
        assert_eq!(r.not_checked, ["laptop"]);
        assert_eq!(r.check_asked_at, Some(late));
        // Its late answer changes nothing.
        let (same, _) = advance(&r, MoveEvent::Surveyed(Ok(survey(vec![block("x")]))), late);
        assert_eq!(same, r);
        // Within the target's minute it goes on waiting.
        let (r, a) = advance(&r, MoveEvent::Tick, late + CHECK_TIMEOUT / 2);
        assert_eq!(r.state, MoveStep::Checking);
        assert_eq!(sends(&a), [s("mini-1", "other")]);
        // The target silent too: a real move starts anyway, noted.
        let (r, a) = advance(&r, MoveEvent::Tick, late + CHECK_TIMEOUT + MIN / 6);
        assert_eq!(r.state, MoveStep::Requested);
        assert_eq!(sends(&a), [s("laptop", "start")]);
        assert_eq!(r.not_checked, ["laptop", "mini-1"]);
        assert!(r.findings.iter().all(|f| !f.blocking));
        assert!(
            r.findings[1]
                .text
                .starts_with("not checked on mini-1 (mini-1 did not answer"),
            "{:?}",
            r.findings
        );
        // Its late answer is ignored.
        let (same, a) = advance(
            &r,
            MoveEvent::Checked(Ok(vec![block("late")])),
            t0() + 5 * MIN,
        );
        assert_eq!(same.state, MoveStep::Requested);
        assert!(a.is_empty());

        // A dry run says it wasn't checked.
        let mut dry = checking(false);
        dry.check_only = true;
        let (dry, a) = advance(&dry, MoveEvent::Tick, t0() + 2 * MIN);
        assert_eq!(dry.state, MoveStep::Done);
        assert_eq!(
            dry.detail.as_deref(),
            Some("not checked (mini-1 did not answer)")
        );
        assert!(sends(&a).is_empty());
    }

    #[test]
    fn a_stray_report_while_checking_begins_no_abort() {
        let r = checking(true);
        for ev in [
            src(MoveStep::Failed),
            src(MoveStep::Aborted),
            tgt(MoveStep::Failed),
        ] {
            let (same, a) = advance(&r, ev, t0());
            assert_eq!(same.state, MoveStep::Checking);
            assert!(a.is_empty(), "{a:?}");
        }
    }

    #[test]
    fn a_target_only_check_skips_the_survey_and_a_dry_run_ends_done() {
        let mut r = checking(false);
        r.check_only = true;
        let (side, cmd) = r.first_command();
        assert_eq!(side, MoveSide::Target);
        let Command::MoveCheck { survey, .. } = cmd else {
            panic!("{cmd:?}")
        };
        assert_eq!(survey, None);
        // A survey answer it never asked for is ignored.
        let (same, _) = advance(&r, MoveEvent::Surveyed(Ok(survey_none())), t0());
        assert_eq!(same, r);
        let (r, a) = advance(&r, MoveEvent::Checked(Ok(vec![note("fine")])), t0());
        assert_eq!(r.state, MoveStep::Done);
        assert_eq!(r.detail.as_deref(), Some("the check passed"));
        assert!(
            a.is_empty(),
            "a dry run starts nothing and pushes nothing: {a:?}"
        );
        // A failed dry run pushes nothing either.
        let mut r = checking(false);
        r.check_only = true;
        let (r, a) = advance(&r, MoveEvent::Checked(Ok(vec![block("no disk")])), t0());
        assert_eq!(r.state, MoveStep::Failed);
        assert!(a.is_empty());
    }

    fn survey_none() -> MoveSurvey {
        MoveSurvey::default()
    }

    #[test]
    fn an_abort_while_checking_ends_it_at_once() {
        let (r, a) = advance(&checking(true), MoveEvent::AbortRequested, t0());
        assert_eq!(r.state, MoveStep::Aborted);
        assert!(a.is_empty(), "nothing to undo anywhere: {a:?}");
        assert!(r.source_done && r.target_done);
    }

    #[test]
    fn a_caller_gone_aborts_only_a_move_still_checking() {
        let (r, a) = advance(&checking(true), MoveEvent::CallerGone, t0());
        assert_eq!(r.state, MoveStep::Aborted);
        assert!(a.is_empty(), "nothing to undo anywhere: {a:?}");
        assert!(r.source_done && r.target_done);
        // Past its check (the start sent): too late, the move goes on.
        let (passed, _) = advance(&checking(false), MoveEvent::Checked(Ok(vec![])), t0());
        assert_eq!(passed.state, MoveStep::Requested);
        let (r, a) = advance(&passed, MoveEvent::CallerGone, t0() + MIN);
        assert_eq!(r, passed);
        assert!(a.is_empty(), "{a:?}");
        // Ended: left as it is.
        let (failed, _) = advance(
            &checking(false),
            MoveEvent::Checked(Ok(vec![block("no room")])),
            t0(),
        );
        let (r, _) = advance(&failed, MoveEvent::CallerGone, t0() + MIN);
        assert_eq!(r, failed);
    }

    #[test]
    fn checks_are_ticked_every_second_at_most() {
        assert_eq!(check_tick(TICK_EVERY), Duration::from_secs(1));
        assert_eq!(
            check_tick(Duration::from_millis(50)),
            Duration::from_millis(50)
        );
        assert!(check_tick(TICK_EVERY) < CHECK_RESEND / 10);
    }

    #[test]
    fn dry_runs_never_show_on_rows_or_block_a_move() {
        let mut store = MoveStore::open(None);
        let mut r = checking(true);
        r.check_only = true;
        store.put(r).unwrap();
        assert_eq!(store.refuse_new("s1", "mini-1"), None);
        assert!(store.overlay(t0()).is_empty());
        // A real move while checking is under way, and shows.
        let mut real = checking(true);
        real.id = "m1111111111111111".into();
        store.put(real).unwrap();
        assert!(store.refuse_new("s1", "mini-1").is_some());
        let o = store.overlay(SystemTime::now());
        assert_eq!(
            o["s1"].moving.as_ref().map(|m| m.step),
            Some(MoveStep::Checking)
        );
    }

    #[test]
    fn a_record_from_an_older_server_reads_without_a_check() {
        let mut v = serde_json::to_value(rec()).unwrap();
        for k in [
            "check",
            "survey_source",
            "check_only",
            "survey",
            "checked",
            "findings",
        ] {
            assert!(v.get(k).is_none(), "{k} left out when unset");
        }
        v["state"] = serde_json::json!("requested");
        let r: MoveRecord = serde_json::from_value(v).unwrap();
        assert!(!r.check && r.findings.is_empty());
        assert_eq!(r.first_command().0, MoveSide::Source);
    }
}
