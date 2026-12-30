//! A move's check, before the session is told anything ([`crate::fleet::proto::capability::MOVE_CHECK`]):
//! the source's survey ([`survey`]: its checkout's refusals, where the repo comes from, the
//! move's estimated size) and the target's check ([`check`]: the repo, where the session would
//! go, free disk, git, Claude Code, the profile and the size limits). Both only read, each part
//! within [`STEP_TIMEOUT`] (one that takes longer is a note, never blocking).
//!
//! Finding texts go to the server and the owner: they name no path of the machine, and errors
//! are said as plain reasons (their detail goes to the agent's log).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use tokio::sync::watch;

use super::jobtmp::JobTmp;
use super::secrets::EnvNeed;
use super::{conversation, git, gitssh, home, pack, ship, source, target, tree, MoveCtx};
use crate::fleet::claude::rewind::{checkout_top, parse_version, TESTED_BELOW, TESTED_FROM};
use crate::fleet::proto::{
    valid_github_project, CheckFinding, CheckKind, GitRoutes, GitSurvey, MoveEstimate, MoveSurvey,
    Skipped,
};

/// The oldest git the move code runs on (`rev-parse --path-format`).
pub const GIT_MIN: (u32, u32, u32) = (2, 31, 0);
/// Free disk kept beyond what a move writes.
pub const DISK_MARGIN: u64 = 512 << 20;
/// How long each part of a check may take (the checkout's survey, the target's look at its
/// repo and disk): within the server's minute for each side, with `claude` calls before it.
pub const STEP_TIMEOUT: Duration = Duration::from_secs(20);
/// How long `claude --version` and `git --version` may take; killed after it.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the source may take to find the session's row (`claude agents`).
pub const ROW_TIMEOUT: Duration = Duration::from_secs(15);

// Each side's worst case stays under the server's deadline for it, so a slow part is said as
// "took too long" here rather than "did not answer" there.
const _: () = assert!(
    ROW_TIMEOUT.as_secs() + STEP_TIMEOUT.as_secs()
        < crate::fleet::server::moves::CHECK_TIMEOUT.as_secs()
);
const _: () = assert!(
    2 * VERSION_TIMEOUT.as_secs() + STEP_TIMEOUT.as_secs()
        < crate::fleet::server::moves::CHECK_TIMEOUT.as_secs()
);

/// A check's answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Survey(MoveSurvey),
    Check(Vec<CheckFinding>),
}

type RunMap = Arc<Mutex<HashMap<String, watch::Receiver<Option<Answer>>>>>;

/// The checks running here, by move id: the server asks again every 20 s while it waits, and a
/// second ask while one runs (or while its blocking part, over its time, still runs) gets that
/// one's answer instead of starting another.
#[derive(Default)]
pub struct Running(RunMap);

/// Held while a check runs, its blocking part included: its entry goes when the last is
/// dropped.
pub struct Hold {
    map: RunMap,
    id: String,
    tx: watch::Sender<Option<Answer>>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        let mine = self.tx.subscribe();
        if map.get(&self.id).is_some_and(|rx| rx.same_channel(&mine)) {
            map.remove(&self.id);
        }
    }
}

impl Running {
    /// `run`'s answer for move `id`, or the answer of the one running for it already.
    pub async fn once<F, Fut>(&self, id: &str, run: F) -> Answer
    where
        F: FnOnce(Arc<Hold>) -> Fut,
        Fut: std::future::Future<Output = Answer>,
    {
        let (waiting, hold) = {
            let mut map = self.0.lock().unwrap_or_else(|p| p.into_inner());
            match map.get(id) {
                Some(rx) => (Some(rx.clone()), None),
                None => {
                    let (tx, rx) = watch::channel(None);
                    map.insert(id.to_owned(), rx);
                    let hold = Hold {
                        map: self.0.clone(),
                        id: id.to_owned(),
                        tx,
                    };
                    (None, Some(Arc::new(hold)))
                }
            }
        };
        if let Some(mut rx) = waiting {
            if let Ok(a) = rx.wait_for(Option::is_some).await {
                return a.clone().expect("waited for an answer");
            }
            // The one running went away without an answer: run it here.
            return Box::pin(self.once(id, run)).await;
        }
        let hold = hold.expect("made above");
        let answer = run(hold.clone()).await;
        hold.tx.send_replace(Some(answer.clone()));
        answer
    }
}

/// [`crate::fleet::proto::Command::MoveSurvey`].
#[derive(Clone, Debug, Default)]
pub struct SurveyCmd {
    pub move_id: String,
    pub session_id: String,
    /// The machine it would move to.
    pub to: String,
    /// The files would go with rsync.
    pub rsync: bool,
    /// The server asks for the whole work tree ([`super::tree`]); an older one doesn't, and is
    /// refused.
    pub tree: bool,
    /// The commits would go with git over these routes ([`super::gitssh`]); `None` from an
    /// older server, refused.
    pub git: Option<GitRoutes>,
}

/// [`crate::fleet::proto::Command::MoveCheck`].
#[derive(Clone, Debug, Default)]
pub struct CheckCmd {
    pub move_id: String,
    pub session_id: String,
    pub from: String,
    pub profile: Option<String>,
    pub repo: Option<String>,
    pub clone: Option<String>,
    /// What the source found; `None` from a source too old to check: refused.
    pub survey: Option<MoveSurvey>,
    pub rsync: bool,
    /// The server asks for the whole work tree ([`super::tree`]); an older one doesn't, and is
    /// refused.
    pub tree: bool,
    /// The commits would go with git over these routes ([`super::gitssh`]); `None` from an
    /// older server, refused.
    pub git: Option<GitRoutes>,
}

/// The blocking finding of a move one end of which needs a newer pooltime: `machine`, or the
/// fleet server.
fn newer_finding(machine: &str) -> CheckFinding {
    CheckFinding::block(CheckKind::Agent, source::newer_needed(machine))
}

fn only(f: CheckFinding) -> MoveSurvey {
    MoveSurvey {
        findings: vec![f],
        ..MoveSurvey::default()
    }
}

fn blocked(kind: CheckKind, text: impl Into<String>) -> MoveSurvey {
    only(CheckFinding::block(kind, text))
}

/// The note for a part of the check that took longer than it may.
fn too_long(what: &str, machine: &str) -> CheckFinding {
    CheckFinding::note(
        CheckKind::Agent,
        format!("not checked: {what} took too long on {machine}"),
    )
}

/// `MoveSurvey` for move `move_id`, once at a time ([`Running`]).
pub async fn survey_once(
    ctx: &MoveCtx,
    profile: &str,
    move_id: &str,
    cmd: SurveyCmd,
) -> MoveSurvey {
    let answer = ctx
        .checks
        .once(move_id, |hold| async move {
            Answer::Survey(survey(ctx, profile, cmd, hold).await)
        })
        .await;
    match answer {
        Answer::Survey(s) => s,
        Answer::Check(_) => blocked(CheckKind::Agent, "this machine is the move's target"),
    }
}

/// `MoveCheck` for move `move_id`, once at a time ([`Running`]).
pub async fn check_once(ctx: &MoveCtx, move_id: &str, cmd: CheckCmd) -> Vec<CheckFinding> {
    let answer = ctx
        .checks
        .once(move_id, |hold| async move {
            Answer::Check(check(ctx, cmd, hold).await)
        })
        .await;
    match answer {
        Answer::Check(f) => f,
        Answer::Survey(_) => vec![CheckFinding::block(
            CheckKind::Agent,
            "this machine is the move's source",
        )],
    }
}

/// `MoveSurvey`: what the source finds of the session (in `profile`) before it is told
/// anything. `hold` is kept until its blocking part ends.
pub async fn survey(ctx: &MoveCtx, profile: &str, cmd: SurveyCmd, hold: Arc<Hold>) -> MoveSurvey {
    if !cmd.tree || cmd.git.is_none() {
        return only(newer_finding("the fleet server"));
    }
    let Ok(prof) = ctx.profile(Some(profile)).cloned() else {
        return blocked(
            CheckKind::Agent,
            format!("the session's profile is not served on {}", ctx.machine),
        );
    };
    let row = match tokio::time::timeout(ROW_TIMEOUT, prof.cli.session_row(&cmd.session_id)).await {
        Err(_) => return only(too_long("finding the session", &ctx.machine)),
        Ok(Ok((row, _))) => row,
        Ok(Err(e)) => {
            tracing::info!(error = %format!("{e:#}"), "move check: the session's row");
            return blocked(
                CheckKind::Session,
                format!("the session is not listed on {}", ctx.machine),
            );
        }
    };
    let Some(cwd) = source::folder_of(&row).filter(|f| f.is_dir()) else {
        return blocked(
            CheckKind::Session,
            "the session's folder is not on this machine",
        );
    };
    let (job, from) = (row.job_id.clone(), ctx.machine.clone());
    let (cfg, synced) = (prof.dir.clone(), ctx.memory_syncs_for(&prof.id).await);
    let deploy = ctx.deploy_compare.clone();
    let (routes, to, move_id, at) = (cmd.git, cmd.to.clone(), cmd.move_id.clone(), cwd.clone());
    let run = tokio::task::spawn_blocking(move || {
        let _hold = hold;
        let places = SurveyPlaces {
            cfg: &cfg,
            job: Some(&job),
            deploy: Some(&deploy),
        };
        let mut s = survey_checkout(&places, &cmd, &cwd);
        s.findings
            .extend(job_tmp_note(&JobTmp::count(&cfg, &job), &from));
        s
    });
    // A blocking task can't be stopped: one over its time is left to end by itself.
    match tokio::time::timeout(STEP_TIMEOUT, run).await {
        Ok(Ok(mut s)) => {
            if !synced {
                s.findings.push(memory_note(&ctx.machine));
            }
            if let Some(routes) = routes {
                s.git = Some(git_survey(ctx, &to, &move_id, routes, &at).await);
            }
            s
        }
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "move check: the survey stopped");
            only(CheckFinding::note(
                CheckKind::Agent,
                format!("not checked: the check stopped on {}", ctx.machine),
            ))
        }
        Err(_) => only(too_long("reading the checkout", &ctx.machine)),
    }
}

/// The note that the session's job has files in its tmp folder on `machine`, deleted with the job
/// once the session moved. How many and their size, never their names.
fn job_tmp_note(tmp: &JobTmp, machine: &str) -> Option<CheckFinding> {
    if tmp.is_empty() {
        return None;
    }
    let holds = if tmp.files == 0 {
        "could not be read".to_owned()
    } else {
        format!(
            "holds {}{} file{} ({}{})",
            if tmp.more || tmp.unreadable {
                "at least "
            } else {
                ""
            },
            tmp.files,
            if tmp.files == 1 { "" } else { "s" },
            target::size(tmp.bytes),
            if tmp.unreadable {
                "; part of it could not be read"
            } else {
                ""
            },
        )
    };
    Some(CheckFinding::note(
        CheckKind::Session,
        format!(
            "the job's tmp folder on {machine} {holds}: its files are deleted there after the \
             move, so copy what is needed into `.scratch/` in the checkout"
        ),
    ))
}

/// The note that the session's project memory does not come along: a move leaves it to config
/// sync, which is off on `machine` or doesn't cover the session's profile there.
fn memory_note(machine: &str) -> CheckFinding {
    CheckFinding::note(
        CheckKind::Profile,
        format!(
            "project memory does not come along: config sync carries it, and is off for the \
             session's profile on {machine}"
        ),
    )
}

/// Whether this machine reaches `machine` over fleet SSH and its agent serves a move's
/// commits there ([`gitssh::probe`]): why not, for a finding (no paths).
pub(super) async fn probe_machine(ctx: &MoveCtx, machine: &str) -> Result<(), String> {
    let Some(ship) = ctx.ship.clone() else {
        return Err(format!(
            "ssh is not set up on {} ([shell] is off, or ssh is missing)",
            ctx.machine
        ));
    };
    let moves = ctx.state_dir.join(super::DIR);
    let dir = crate::fleet::tls::create_private_dir(&moves)
        .and_then(|()| {
            tempfile::Builder::new()
                .prefix("probe-")
                .tempdir_in(&moves)
                .map_err(anyhow::Error::from)
        })
        .map_err(|e| super::server_note(&format!("{e:#}")))?;
    let probed = async {
        let ssh = ship.git_ssh(dir.path(), machine).await?;
        gitssh::probe(&ssh).await
    };
    match tokio::time::timeout(STEP_TIMEOUT, probed).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => {
            tracing::info!(error = %format!("{e:#}"), "move check: ssh to {machine}");
            Err(super::server_note(&ship::reason_of(&e)))
        }
        Err(_) => Err("ssh did not answer in time".into()),
    }
}

/// The source's look at the git ways for a move to `to` over `routes` of the session working
/// in `cwd`: ssh to the target (when it may push there), whether its commit is on the git
/// remote, and else whether the remote takes the move's temporary branch (`push --dry-run`).
async fn git_survey(
    ctx: &MoveCtx,
    to: &str,
    move_id: &str,
    routes: GitRoutes,
    cwd: &Path,
) -> GitSurvey {
    let mut g = GitSurvey::default();
    if routes.push {
        match probe_machine(ctx, to).await {
            Ok(()) => g.push_ssh = Some(true),
            Err(e) => {
                g.push_ssh = Some(false);
                g.why
                    .push(format!("{} can't reach {to} over ssh: {e}", ctx.machine));
            }
        }
    }
    let (c, mid) = (cwd.to_path_buf(), move_id.to_owned());
    let remote = tokio::task::spawn_blocking(move || -> anyhow::Result<(bool, Option<String>)> {
        let top = checkout_top(&c)?.context("not in a git checkout")?;
        let head = super::git_out(&top, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        let branch = super::git_out(&top, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
        let remote = git::remote_of(&top, branch.as_deref());
        // As the remote says now: a remote-tracking branch may be stale.
        if gitssh::on_remote(&top, &head, &remote).unwrap_or(false) {
            return Ok((true, None));
        }
        let pushed = gitssh::push_dry_run(&top, &remote, &head, &mid);
        Ok((
            false,
            Some(pushed.err().map(|e| format!("{e:#}")).unwrap_or_default()),
        ))
    });
    match tokio::time::timeout(STEP_TIMEOUT, remote).await {
        Ok(Ok(Ok((on, dry)))) => {
            g.on_remote = on;
            if let Some(err) = dry {
                g.remote_push = Some(err.is_empty());
                if !err.is_empty() {
                    g.why.push(format!(
                        "the git remote takes no push from {}: {}",
                        ctx.machine,
                        super::server_note(&err)
                    ));
                }
            }
        }
        Ok(Ok(Err(e))) => {
            tracing::info!(error = %format!("{e:#}"), "move check: the git remote");
            g.why.push("the git remote could not be checked".into());
        }
        Ok(Err(_)) | Err(_) => g.why.push("the git remote did not answer in time".into()),
    }
    g
}

/// Where a survey looks.
pub struct SurveyPlaces<'a> {
    /// The session's profile folder.
    pub cfg: &'a Path,
    /// The session's job there.
    pub job: Option<&'a str>,
    /// Bitwarden's Deploy collection here, for a whole-tree move's env keys (`None`: not
    /// compared).
    pub deploy: Option<&'a super::DeployRead>,
}

/// [`survey`] of the session working in `cwd` (a blocking call).
pub fn survey_checkout(p: &SurveyPlaces<'_>, cmd: &SurveyCmd, cwd: &Path) -> MoveSurvey {
    let top = match checkout_top(cwd) {
        Ok(Some(t)) => t,
        Ok(None) => {
            return blocked(
                CheckKind::Checkout,
                "the session's folder is not in a git checkout; moving such a session is not \
                 supported",
            )
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "move check: finding the checkout");
            return blocked(
                CheckKind::Checkout,
                "pooltime could not read the session's checkout (the agent's log says why)",
            );
        }
    };
    let mut s = MoveSurvey::default();
    match git::refuse(&top) {
        Ok(Some(why)) => s
            .findings
            .push(CheckFinding::block(CheckKind::Checkout, why)),
        Ok(None) => {}
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "move check: checking the checkout");
            s.findings.push(CheckFinding::block(
                CheckKind::Checkout,
                "pooltime could not check the session's checkout (the agent's log says why)",
            ));
        }
    }
    let (branch, _, github) = git::identity(&top);
    (s.branch, s.github) = (branch, github);
    s.upstream = s.branch.as_ref().and_then(|_| git::upstream_of(&top));
    s.worktree = worktree_name(&top);
    let ids = conversation::Ids::of(p.cfg, p.job, &cmd.session_id)
        .and_then(|ids| ids.transcript_or_why(p.cfg).map(|_| ids));
    let ids = match ids {
        Ok(ids) => ids,
        Err(e) => {
            s.findings
                .push(CheckFinding::block(CheckKind::Session, format!("{e:#}")));
            return s;
        }
    };
    // The whole work tree: measured as it would go (its git-ignored files beside git's part),
    // refused with another checkout in it or env keys Deploy can't give back as they are here.
    let mut left;
    let whole = match tree::gather(&top) {
        Ok(g) => {
            if let Some(why) = g.refusal() {
                s.findings
                    .push(CheckFinding::block(CheckKind::Checkout, why));
            }
            if let Some(f) = env_finding(p, &top, &g.env_files) {
                s.findings.push(f);
            }
            if g.plus_lines > 0 {
                s.findings.push(CheckFinding::note(
                    CheckKind::Checkout,
                    "the `+` lines in the checkout's .pooltime/move are ignored: the whole work \
                     tree moves (only `-` lines, the project's excludes, still count)",
                ));
            }
            left = g.left;
            g.bytes + git::changed_bytes(&top)
        }
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "move check: gathering the work tree");
            s.findings.push(CheckFinding::block(
                CheckKind::Checkout,
                "pooltime could not read the session's work tree (the agent's log says why)",
            ));
            return s;
        }
    };
    let conv = conversation::files(p.cfg, &ids);
    s.estimate = Some(estimate(&conv.files, &top, whole));
    left.extend(conv.left);
    s.findings.extend(left_finding(left));
    s
}

/// The most of what stays the check names.
const LEFT_SHOWN: usize = 20;

/// What the check says of what a move leaves on this machine (names and why, never content);
/// the env files, whose keys come back, are [`env_finding`]'s.
fn left_finding(mut left: Vec<Skipped>) -> Option<CheckFinding> {
    left.retain(|s| s.why != tree::ENV_LEFT);
    if left.is_empty() {
        return None;
    }
    let more = left.len().saturating_sub(LEFT_SHOWN);
    let mut list: Vec<String> = left
        .iter()
        .take(LEFT_SHOWN)
        .map(|s| format!("{} ({})", s.path, s.why))
        .collect();
    if more > 0 {
        list.push(format!("and {more} more"));
    }
    Some(CheckFinding::note(
        CheckKind::Checkout,
        format!("stays on this machine, not moved: {}", list.join("; ")),
    ))
}

/// The size of a regular file, else 0.
fn size(p: &Path) -> u64 {
    std::fs::symlink_metadata(p)
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len())
}

/// What the check says of the env files `envs` of a whole-tree move's checkout `top`: their
/// keys come from Bitwarden's Deploy collection on the target (a note naming files and keys),
/// or Deploy lacks one or holds another value (blocking; [`tree::deploy_refusal`]).
fn env_finding(p: &SurveyPlaces<'_>, top: &Path, envs: &[EnvNeed]) -> Option<CheckFinding> {
    if envs.iter().all(|e| e.keys.is_empty()) {
        return None;
    }
    if let Some(read) = p.deploy {
        if let Some(why) = tree::deploy_refusal(top, envs, &|| read()) {
            return Some(CheckFinding::block(CheckKind::Checkout, why));
        }
    }
    let list: Vec<String> = envs
        .iter()
        .filter(|e| !e.keys.is_empty())
        .map(|e| format!("{} ({})", e.path.display(), e.keys.join(", ")))
        .collect();
    Some(CheckFinding::note(
        CheckKind::Checkout,
        format!(
            "env files whose keys come from Bitwarden's Deploy collection on the target, never \
             copied: {}",
            list.join("; ")
        ),
    ))
}

/// About how much moving the session in the checkout `top` writes (see [`MoveEstimate`]);
/// `conv`: the conversation's files ([`conversation::files`]); `files_bytes`: the whole work
/// tree's ([`tree`]).
fn estimate(conv: &[(PathBuf, PathBuf)], top: &Path, files_bytes: u64) -> MoveEstimate {
    MoveEstimate {
        files_bytes,
        conversation_bytes: conv.iter().map(|(f, _)| size(f)).sum(),
        pack_bytes: pack::compressed_size(conv.iter().map(|(f, _)| f.as_path())) + files_bytes,
        repo_bytes: git::objects_bytes(top),
    }
}

/// The name of the Claude Code worktree (`<repo>/.claude/worktrees/<name>`) the checkout `top`
/// is, when it is one with a plain name.
pub fn worktree_name(top: &Path) -> Option<String> {
    let parent = top.parent()?;
    if !parent.ends_with(".claude/worktrees") {
        return None;
    }
    let name = top.file_name()?.to_str()?;
    plain_name(name).then(|| name.to_owned())
}

/// A folder name safe to make: not empty, not hidden or an option, plain characters only.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// What a version probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Its output.
    Found(String),
    /// The tool is not there, or failed.
    Missing,
    /// It did not answer in time (killed).
    TimedOut,
}

/// `MoveCheck`: what this machine (the target) finds of a session coming from `cmd.from`.
pub async fn check(ctx: &MoveCtx, cmd: CheckCmd, hold: Arc<Hold>) -> Vec<CheckFinding> {
    let mut out = Vec::new();
    // Both ends and the server must move it the current way: an older one is named.
    if cmd.survey.is_none() {
        return vec![newer_finding(&cmd.from)];
    }
    if !cmd.tree || cmd.git.is_none() {
        return vec![newer_finding("the fleet server")];
    }
    match ctx.profile(cmd.profile.as_deref()) {
        Ok(p) => {
            if !ctx.memory_syncs_for(&p.id).await {
                out.push(memory_note(&ctx.machine));
            }
            let probe = match p.cli.run_for(&["--version"], None, VERSION_TIMEOUT).await {
                Ok(v) => Probe::Found(v),
                Err(e) if format!("{e}").contains("timed out") => Probe::TimedOut,
                Err(e) => {
                    tracing::info!(error = %format!("{e:#}"), "move check: claude --version");
                    Probe::Missing
                }
            };
            out.extend(claude_finding(&ctx.machine, &probe));
        }
        Err(_) => out.push(CheckFinding::block(
            CheckKind::Profile,
            format!(
                "{} does not serve the session's profile{}",
                ctx.machine,
                cmd.profile
                    .as_deref()
                    .map(|p| format!(" {p}"))
                    .unwrap_or_default()
            ),
        )),
    }
    // How the commits would go: the target's ssh to the source first.
    let git_way = match cmd.git {
        Some(routes) => {
            let fetch = match routes.fetch {
                true => Some(probe_machine(ctx, &cmd.from).await),
                false => None,
            };
            Some(gitssh::way_finding(
                &cmd.from,
                &ctx.machine,
                routes,
                fetch.as_ref(),
                cmd.survey.as_ref().and_then(|s| s.git.as_ref()),
            ))
        }
        None => None,
    };
    let git_version = git_version().await;
    let repos = (ctx.repos)();
    let (machine, clone_root, state_dir, home) = (
        ctx.machine.clone(),
        ctx.clone_root.clone(),
        ctx.state_dir.clone(),
        ctx.home.clone(),
    );
    let run = tokio::task::spawn_blocking(move || {
        let _hold = hold;
        let h = Here {
            machine: &machine,
            repos: &repos,
            clone_root: &clone_root,
            state_dir: &state_dir,
            home: &home,
            git_version,
            free: &|p| crate::fleet::agent::resources::disk_usage(p).map(|(free, _)| free),
            volume: &device,
        };
        check_here(&h, &cmd)
    });
    match tokio::time::timeout(STEP_TIMEOUT, run).await {
        Ok(Ok(f)) => out.extend(f),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "move check: the check stopped");
            out.push(CheckFinding::note(
                CheckKind::Agent,
                format!("not checked: the check stopped on {}", ctx.machine),
            ));
        }
        Err(_) => out.push(too_long("looking at the repo and disk", &ctx.machine)),
    }
    out.extend(git_way);
    out
}

/// Claude Code's version here against the range moving is tested on.
pub fn claude_finding(machine: &str, probe: &Probe) -> Option<CheckFinding> {
    let (a, b, c) = TESTED_FROM;
    let (x, y, _) = TESTED_BELOW;
    let version = match probe {
        Probe::TimedOut => return Some(too_long("claude --version", machine)),
        Probe::Missing => {
            return Some(CheckFinding::block(
                CheckKind::Claude,
                format!(
                    "Claude Code does not answer on {machine} (claude --version), so the \
                     session can't be resumed there"
                ),
            ))
        }
        Probe::Found(v) => v.lines().next().unwrap_or("").trim(),
    };
    let shown = version.strip_suffix(" (Claude Code)").unwrap_or(version);
    match parse_version(version) {
        Some(v) if v >= TESTED_FROM && v < TESTED_BELOW => None,
        _ => Some(CheckFinding::block(
            CheckKind::Claude,
            format!(
                "moving is tested with Claude Code {a}.{b}.{c} up to (not including) {x}.{y}; \
                 {machine} has {shown}"
            ),
        )),
    }
}

/// `git --version`'s first line, killed after [`VERSION_TIMEOUT`].
async fn git_version() -> Probe {
    let mut cmd = tokio::process::Command::from(crate::fleet::git::command());
    cmd.arg("--version").kill_on_drop(true);
    match tokio::time::timeout(VERSION_TIMEOUT, cmd.output()).await {
        Err(_) => Probe::TimedOut,
        Ok(Ok(out)) if out.status.success() => {
            Probe::Found(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        }
        Ok(_) => Probe::Missing,
    }
}

/// What the target checks without async calls.
pub struct Here<'a> {
    pub machine: &'a str,
    /// The configured repos (name to folder).
    pub repos: &'a BTreeMap<String, String>,
    /// Where a repo missing here is cloned.
    pub clone_root: &'a Path,
    /// The agent's folder (a session's home records).
    pub state_dir: &'a Path,
    /// The home folder: the conversation goes under it.
    pub home: &'a Path,
    /// `git --version`.
    pub git_version: Probe,
    /// Free bytes of the volume holding a folder.
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    /// The volume (device) holding a folder.
    pub volume: &'a dyn Fn(&Path) -> Option<u64>,
}

/// The device of the volume holding `p`.
fn device(p: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).ok().map(|m| m.dev())
}

/// [`check`]'s findings but the profile and Claude Code (a blocking call).
pub fn check_here(h: &Here<'_>, cmd: &CheckCmd) -> Vec<CheckFinding> {
    let mut out = Vec::new();
    out.extend(git_finding(h.machine, &h.git_version));
    let survey = cmd.survey.clone().unwrap_or_default();
    let repo = cmd
        .repo
        .as_ref()
        .and_then(|r| h.repos.get(r))
        .map(PathBuf::from)
        .filter(|d| d.is_dir());
    let project = cmd
        .clone
        .as_deref()
        .or(survey.github.as_deref())
        .filter(|p| valid_github_project(p));
    let repo_word = cmd
        .repo
        .as_deref()
        .map(|r| format!(" {r}"))
        .unwrap_or_default();
    // Where the checkout's files would be written.
    let place = match (&repo, project) {
        (Some(r), _) => {
            out.push(destination(h, cmd, &survey, r));
            r.clone()
        }
        (None, Some(p)) => {
            if writable_place(h.clone_root) {
                out.push(CheckFinding::note(
                    CheckKind::Repo,
                    format!("{} has no copy of the repo; it would clone {p}", h.machine),
                ));
                out.push(CheckFinding::note(
                    CheckKind::Destination,
                    "a new worktree in the new clone",
                ));
            } else {
                out.push(CheckFinding::block(
                    CheckKind::Repo,
                    format!(
                        "{} has no copy of the repo, and the folder it clones {p} into can't be \
                         written",
                        h.machine
                    ),
                ));
            }
            h.clone_root.to_path_buf()
        }
        (None, None) => {
            out.push(CheckFinding::block(
                CheckKind::Repo,
                format!(
                    "{} has no copy of the session's repo{repo_word}, and it can't be cloned",
                    h.machine
                ),
            ));
            return out;
        }
    };
    if let Some(e) = &survey.estimate {
        let clone_bytes = if repo.is_none() { e.repo_bytes } else { 0 };
        let places = [
            (place, e.files_bytes + clone_bytes),
            (h.home.to_path_buf(), e.conversation_bytes),
        ];
        out.extend(disk_findings(h, &places));
        out.extend(size_finding(e, cmd.rsync));
    }
    out
}

/// Free disk on each volume against what the move writes there (`places`: a folder and the
/// bytes written under it; two folders on one volume count together).
fn disk_findings(h: &Here<'_>, places: &[(PathBuf, u64)]) -> Vec<CheckFinding> {
    // (volume, a folder on it, bytes)
    let mut volumes: Vec<(Option<u64>, PathBuf, u64)> = Vec::new();
    for (p, need) in places {
        let Some(dir) = existing(p) else { continue };
        let dev = (h.volume)(&dir);
        match volumes.iter_mut().find(|v| dev.is_some() && v.0 == dev) {
            Some(v) => v.2 += need,
            None => volumes.push((dev, dir, *need)),
        }
    }
    volumes
        .iter()
        .filter_map(|(_, dir, need)| disk_finding(h.machine, (h.free)(dir), *need))
        .collect()
}

/// git here against what the move code needs.
pub fn git_finding(machine: &str, probe: &Probe) -> Option<CheckFinding> {
    let word = |(a, b, _): (u32, u32, u32)| format!("{a}.{b}");
    let v = match probe {
        Probe::TimedOut => return Some(too_long("git --version", machine)),
        Probe::Missing => {
            return Some(CheckFinding::block(
                CheckKind::Git,
                format!("git does not run on {machine}"),
            ))
        }
        Probe::Found(v) => v.as_str(),
    };
    let shown = v.trim().strip_prefix("git version ").unwrap_or(v.trim());
    match parse_version(v) {
        Some(n) if n >= GIT_MIN => None,
        _ => Some(CheckFinding::block(
            CheckKind::Git,
            format!(
                "{machine} has git {shown}; moving needs git {} or newer",
                word(GIT_MIN)
            ),
        )),
    }
}

/// Whether the repo's main checkout `repo` has nothing changed (the move makes sure of the
/// rest, and falls back to a worktree).
fn main_clean(repo: &Path) -> bool {
    crate::fleet::git::git_out(repo, &["status", "--porcelain"])
        .is_some_and(|s| s.trim().is_empty())
}

/// Where the session would go in the repo `repo` here; when that is surely a new worktree,
/// that `.claude/worktrees` can be made there.
fn destination(h: &Here<'_>, cmd: &CheckCmd, survey: &MoveSurvey, repo: &Path) -> CheckFinding {
    let root = repo.join(".claude").join("worktrees");
    let keep = survey.worktree.as_deref().filter(|n| plain_name(n));
    // The main checkout's branch when it is on the session's line (the same branch, or one
    // with its upstream): then a worktree beside it is named after the session's branch, as
    // the move names it.
    let on_main = git::main_line(repo)
        .filter(|(b, _, up)| {
            git::same_line(
                survey.branch.as_deref(),
                survey.upstream.as_deref(),
                Some(b),
                up.as_deref(),
            )
        })
        .map(|(b, _, _)| b);
    let aside = on_main
        .as_ref()
        .and(survey.branch.as_deref())
        .and_then(|b| git::aside_folder(repo, &root, b));
    let name = match aside {
        Some((n, _)) => n,
        None => target::pick_name(&root, &cmd.session_id, keep)
            .unwrap_or_else(|_| "a new name".to_owned()),
    };
    let worktree = format!("a new worktree .claude/worktrees/{name}");
    let went_home = home::get(h.state_dir, &cmd.session_id, cmd.profile.as_deref())
        .is_some_and(|r| r.home.top.is_dir());
    let main = on_main.filter(|_| main_clean(repo));
    let main = main.as_deref();
    let text = if went_home {
        format!("back to its old checkout here if that is as it left it, else {worktree}")
    } else if let Some(b) = main {
        format!(
            "the main checkout (on {b} and clean) if it is at or behind the session's commit, \
             else {worktree}"
        )
    } else if !writable_place(&root) {
        return CheckFinding::block(
            CheckKind::Destination,
            "the repo's .claude/worktrees folder can't be written here",
        );
    } else {
        worktree
    };
    CheckFinding::note(CheckKind::Destination, text)
}

/// Free disk on a volume against what the move writes there (`need`), with [`DISK_MARGIN`].
pub fn disk_finding(machine: &str, free: Option<u64>, need: u64) -> Option<CheckFinding> {
    let want = need.saturating_add(DISK_MARGIN);
    match free {
        None => Some(CheckFinding::note(
            CheckKind::Disk,
            format!("could not read the free disk on {machine}"),
        )),
        Some(f) if f < want => Some(CheckFinding::block(
            CheckKind::Disk,
            format!(
                "{machine} has {} free where the session's files would go; the move writes \
                 about {} there and needs {} free to go ahead",
                ship::size_word(f),
                ship::size_word(need),
                ship::size_word(want)
            ),
        )),
        Some(_) => None,
    }
}

/// The estimate against the pack's limit (when the files go as a pack: no rsync, or over
/// rsync's limit). It blocks at the limit itself: the session, asked to clean first, must not
/// clean for a move that can't go.
pub fn size_finding(e: &MoveEstimate, rsync: bool) -> Option<CheckFinding> {
    let as_pack = !rsync || e.files_bytes + e.conversation_bytes > ship::RSYNC_MAX;
    if !as_pack || e.pack_bytes <= pack::PACK_MAX {
        return None;
    }
    let why = if rsync {
        format!(
            "over the {} a move copies with rsync, so it would go as a pack",
            ship::size_word(ship::RSYNC_MAX)
        )
    } else {
        "rsync over ssh isn't possible between these machines".to_owned()
    };
    let text = format!(
        "the move's pack would be about {}, and its limit is {} ({why})",
        ship::size_word(e.pack_bytes),
        ship::size_word(pack::PACK_MAX)
    );
    Some(CheckFinding::block(CheckKind::Size, text))
}

/// `p`, else its nearest folder above that exists.
fn existing(p: &Path) -> Option<PathBuf> {
    p.ancestors().find(|a| a.is_dir()).map(Path::to_path_buf)
}

/// Whether the folder `p` can be made (or written, when it is there): the nearest folder of it
/// that exists can be written by this user.
fn writable_place(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(dir) = existing(p) else {
        return false;
    };
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is NUL-terminated.
    unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "8e1b4946-9a00-4707-9744-fc42659b67c7";
    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    fn git(dir: &Path, args: &[&str]) {
        let out = crate::fleet::git::command()
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-qm", "one"]);
    }

    fn here<'a>(
        repos: &'a BTreeMap<String, String>,
        root: &'a Path,
        free: &'a dyn Fn(&Path) -> Option<u64>,
    ) -> Here<'a> {
        Here {
            machine: "mini-1",
            repos,
            clone_root: root,
            state_dir: root,
            home: root,
            git_version: Probe::Found("git version 2.45.1".into()),
            free,
            volume: &device,
        }
    }

    fn cmd(survey: Option<MoveSurvey>) -> CheckCmd {
        CheckCmd {
            session_id: SID.into(),
            from: "laptop".into(),
            repo: Some("app".into()),
            survey,
            ..CheckCmd::default()
        }
    }

    fn blocking(f: &[CheckFinding]) -> Vec<CheckKind> {
        f.iter().filter(|f| f.blocking).map(|f| f.kind).collect()
    }

    fn dest(f: &[CheckFinding]) -> &CheckFinding {
        f.iter().find(|f| f.kind == CheckKind::Destination).unwrap()
    }

    #[test]
    fn a_repo_here_passes_and_says_where_the_session_goes() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        repo(&app);
        let repos = BTreeMap::from([("app".to_owned(), app.display().to_string())]);
        let free = |_: &Path| Some(100 * GIB);
        let h = here(&repos, tmp.path(), &free);
        let mut survey = MoveSurvey {
            branch: Some("feat".into()),
            worktree: Some("fix".into()),
            estimate: Some(MoveEstimate::default()),
            ..MoveSurvey::default()
        };
        // The main checkout is on another branch: surely a new worktree, with the source's name.
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert!(blocking(&f).is_empty(), "{f:?}");
        assert_eq!(dest(&f).text, "a new worktree .claude/worktrees/fix");
        // Its name taken here: the moved name.
        std::fs::create_dir_all(app.join(".claude/worktrees/fix")).unwrap();
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert!(
            dest(&f).text.ends_with(".claude/worktrees/moved-8e1b4946"),
            "{}",
            dest(&f).text
        );
        // On the session's branch and clean: the main checkout may take it.
        survey.branch = Some("main".into());
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert_eq!(
            dest(&f).text,
            "the main checkout (on main and clean) if it is at or behind the session's commit, \
             else a new worktree .claude/worktrees/main"
        );
        // Changed: not the main checkout; a worktree named after the branch.
        std::fs::write(app.join("a.txt"), "changed\n").unwrap();
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert_eq!(dest(&f).text, "a new worktree .claude/worktrees/main");
        // A session on another branch with the main checkout's upstream: its line too, named
        // after the session's branch, as the move names it (folder and branch moved on together
        // when that folder is taken).
        git(&app, &["remote", "add", "origin", "/nowhere/origin.git"]);
        git(&app, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        git(
            &app,
            &["branch", "-q", "--set-upstream-to=origin/main", "main"],
        );
        let trunk = MoveSurvey {
            branch: Some("trunk".into()),
            upstream: Some("origin/main".into()),
            ..survey.clone()
        };
        let f = check_here(&h, &cmd(Some(trunk.clone())));
        assert_eq!(dest(&f).text, "a new worktree .claude/worktrees/trunk");
        std::fs::create_dir_all(app.join(".claude/worktrees/trunk")).unwrap();
        let f = check_here(&h, &cmd(Some(trunk.clone())));
        assert_eq!(
            dest(&f).text,
            "a new worktree .claude/worktrees/trunk-moved-1"
        );
        // Clean again: the main checkout first, named by its own branch.
        std::fs::write(app.join("a.txt"), "a\n").unwrap();
        let f = check_here(&h, &cmd(Some(trunk)));
        assert_eq!(
            dest(&f).text,
            "the main checkout (on main and clean) if it is at or behind the session's commit, \
             else a new worktree .claude/worktrees/trunk-moved-1"
        );
        std::fs::remove_dir(app.join(".claude/worktrees/trunk")).unwrap();
        // No path of this machine is named.
        let home = tmp.path().display().to_string();
        assert!(f.iter().all(|x| !x.text.contains(&home)), "{f:?}");
        // The check made nothing.
        assert!(!app.join(".claude/worktrees/moved-8e1b4946").exists());
    }

    #[test]
    fn an_unwritable_worktrees_folder_blocks_only_a_new_worktree() {
        if unsafe { libc::geteuid() } == 0 {
            return; // root writes anywhere
        }
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        repo(&app);
        std::fs::create_dir_all(app.join(".claude/worktrees")).unwrap();
        let wt = app.join(".claude/worktrees");
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o500)).unwrap();
        let repos = BTreeMap::from([("app".to_owned(), app.display().to_string())]);
        let free = |_: &Path| Some(100 * GIB);
        let h = here(&repos, tmp.path(), &free);
        let survey = |b: &str| MoveSurvey {
            branch: Some(b.into()),
            ..MoveSurvey::default()
        };
        let f = check_here(&h, &cmd(Some(survey("feat"))));
        let main = check_here(&h, &cmd(Some(survey("main"))));
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(blocking(&f), [CheckKind::Destination], "{f:?}");
        // The main checkout can take it: not blocked.
        assert!(blocking(&main).is_empty(), "{main:?}");
    }

    #[test]
    fn a_missing_repo_is_cloned_or_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let repos = BTreeMap::new();
        let free = |_: &Path| Some(100 * GIB);
        let clones = tmp.path().join("clones");
        let mut h = here(&repos, &clones, &free);
        h.state_dir = tmp.path();
        h.home = tmp.path();
        let f = check_here(&h, &cmd(None));
        assert_eq!(blocking(&f), [CheckKind::Repo]);
        assert_eq!(
            f[0].text,
            "mini-1 has no copy of the session's repo app, and it can't be cloned"
        );
        let survey = MoveSurvey {
            github: Some("acme/app".into()),
            ..MoveSurvey::default()
        };
        let f = check_here(&h, &cmd(Some(survey.clone())));
        assert!(blocking(&f).is_empty(), "{f:?}");
        assert!(f.iter().any(|x| x.text.contains("it would clone acme/app")));
        // Nothing made: the clone folder is not there yet.
        assert!(!clones.exists());
        // Where the clone would go can't be written.
        let ro = tmp.path().join("ro");
        std::fs::create_dir(&ro).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
        let in_ro = ro.join("clones");
        h.clone_root = &in_ro;
        let f = check_here(&h, &cmd(Some(survey)));
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root may write anywhere: only checked as another user.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(blocking(&f), [CheckKind::Repo], "{f:?}");
        }
    }

    #[test]
    fn free_disk_must_cover_the_move_and_a_fixed_margin() {
        assert_eq!(disk_finding("mini-1", Some(2 * GIB), GIB), None);
        let f = disk_finding("mini-1", Some(GIB + 256 * MIB), GIB).unwrap();
        assert!(f.blocking);
        assert_eq!(
            f.text,
            "mini-1 has 1.2 GiB free where the session's files would go; the move writes about \
             1 GiB there and needs 1.5 GiB free to go ahead"
        );
        assert_eq!(
            disk_finding("mini-1", Some(8 * GIB + 512 * MIB), 8 * GIB),
            None
        );
        // Unknown: said, not blocking.
        assert!(!disk_finding("mini-1", None, GIB).unwrap().blocking);

        // Through the check: the checkout's volume (with a clone) and the home's.
        let tmp = tempfile::tempdir().unwrap();
        let repos = BTreeMap::new();
        let free = |_: &Path| Some(2 * GIB);
        let h = here(&repos, tmp.path(), &free);
        let est = |files, conversation| MoveSurvey {
            github: Some("acme/app".into()),
            estimate: Some(MoveEstimate {
                files_bytes: files,
                conversation_bytes: conversation,
                repo_bytes: GIB / 2,
                ..MoveEstimate::default()
            }),
            ..MoveSurvey::default()
        };
        // 1 GiB + a 0.5 GiB clone + the margin: fits 2 GiB.
        assert!(blocking(&check_here(&h, &cmd(Some(est(GIB, 0))))).is_empty());
        // The conversation on the same volume counts too.
        let f = check_here(&h, &cmd(Some(est(GIB, GIB))));
        assert_eq!(blocking(&f), [CheckKind::Disk], "{f:?}");
        // On different volumes each is checked alone: the home's lacks room.
        let home = tempfile::tempdir().unwrap();
        let homes = home.path().to_path_buf();
        let free2 = move |p: &Path| {
            Some(if p.starts_with(&homes) {
                GIB
            } else {
                100 * GIB
            })
        };
        let homes = home.path().to_path_buf();
        let vol = move |p: &Path| Some(u64::from(p.starts_with(&homes)));
        let mut h2 = here(&repos, tmp.path(), &free2);
        h2.home = home.path();
        h2.volume = &vol;
        let f = check_here(&h2, &cmd(Some(est(GIB, GIB))));
        assert_eq!(blocking(&f), [CheckKind::Disk], "{f:?}");
        assert!(
            f.iter()
                .any(|x| x.text.starts_with("mini-1 has 1 GiB free")),
            "{f:?}"
        );
        // The home's volume with room: passes, the checkout's having plenty.
        let f = check_here(&h2, &cmd(Some(est(GIB, 0))));
        assert!(blocking(&f).is_empty(), "{f:?}");
    }

    #[test]
    fn git_must_be_new_enough() {
        let found = |v: &str| Probe::Found(v.into());
        assert_eq!(git_finding("mini-1", &found("git version 2.45.1")), None);
        // Older than 2.40 is fine now that nothing is merged into a main checkout.
        assert_eq!(
            git_finding("mini-1", &found("git version 2.39.5 (Apple Git-154)")),
            None
        );
        let f = git_finding("mini-1", &found("git version 2.25.1")).unwrap();
        assert!(f.blocking);
        assert_eq!(
            f.text,
            "mini-1 has git 2.25.1; moving needs git 2.31 or newer"
        );
        assert!(git_finding("mini-1", &Probe::Missing).unwrap().blocking);
        // Too slow to answer: said, never blocking.
        let slow = git_finding("mini-1", &Probe::TimedOut).unwrap();
        assert!(!slow.blocking);
        assert_eq!(
            slow.text,
            "not checked: git --version took too long on mini-1"
        );
        // Through the check.
        let tmp = tempfile::tempdir().unwrap();
        let repos = BTreeMap::new();
        let free = |_: &Path| None;
        let mut h = here(&repos, tmp.path(), &free);
        h.git_version = Probe::Missing;
        assert!(check_here(&h, &cmd(None))
            .iter()
            .any(|f| f.kind == CheckKind::Git && f.blocking));
    }

    #[test]
    fn claude_code_must_be_in_the_tested_range() {
        let (a, b, c) = TESTED_FROM;
        let ok = Probe::Found(format!("{a}.{b}.{c} (Claude Code)"));
        assert_eq!(claude_finding("mini-1", &ok), None);
        let f = claude_finding("mini-1", &Probe::Found("1.0.0 (Claude Code)".into())).unwrap();
        assert!(f.blocking);
        assert!(f.text.ends_with("mini-1 has 1.0.0"), "{}", f.text);
        assert!(claude_finding("mini-1", &Probe::Missing).unwrap().blocking);
        assert!(!claude_finding("mini-1", &Probe::TimedOut).unwrap().blocking);
    }

    #[tokio::test]
    async fn a_second_ask_while_a_check_runs_gets_its_answer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let running = Arc::new(Running::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let (go, wait) = tokio::sync::oneshot::channel::<()>();
        let kept: Arc<Mutex<Option<Arc<Hold>>>> = Arc::default();
        let first = {
            let (running, runs, kept) = (running.clone(), runs.clone(), kept.clone());
            tokio::spawn(async move {
                running
                    .once("m1", |hold| async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        // Its blocking part goes on after the answer.
                        *kept.lock().unwrap() = Some(hold);
                        wait.await.unwrap();
                        Answer::Check(vec![])
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = {
            let (running, runs) = (running.clone(), runs.clone());
            tokio::spawn(async move {
                running
                    .once("m1", |_| async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        Answer::Check(vec![CheckFinding::note(CheckKind::Agent, "again")])
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        go.send(()).unwrap();
        assert_eq!(first.await.unwrap(), Answer::Check(vec![]));
        assert_eq!(second.await.unwrap(), Answer::Check(vec![]));
        // Answered, its blocking part still running: a third ask gets the same answer.
        let third = running
            .once("m1", |_| async {
                Answer::Check(vec![CheckFinding::note(CheckKind::Agent, "x")])
            })
            .await;
        assert_eq!(third, Answer::Check(vec![]));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        // Once it has ended, a new ask runs again; another move never waits.
        kept.lock().unwrap().take();
        let again = running
            .once("m1", |_| async {
                Answer::Check(vec![CheckFinding::note(CheckKind::Agent, "new")])
            })
            .await;
        assert_ne!(again, Answer::Check(vec![]));
        let other = running
            .once("m2", |_| async { Answer::Survey(MoveSurvey::default()) })
            .await;
        assert_eq!(other, Answer::Survey(MoveSurvey::default()));
    }

    #[test]
    fn a_pack_over_its_limit_blocks() {
        let est = |files: u64, pack: u64| MoveEstimate {
            files_bytes: files,
            pack_bytes: pack,
            ..MoveEstimate::default()
        };
        assert_eq!(size_finding(&est(10 * MIB, 5 * MIB), false), None);
        // Over: blocks (before the session is asked to clean).
        let f = size_finding(&est(300 * MIB, 250 * MIB), false).unwrap();
        assert!(f.blocking);
        assert!(f.text.contains("its limit is 200.0 MiB"), "{}", f.text);
        // With rsync it goes, up to rsync's limit.
        assert_eq!(size_finding(&est(500 * MIB, 450 * MIB), true), None);
        assert!(
            size_finding(&est(11 << 30, 11 << 30), true)
                .unwrap()
                .blocking
        );
    }

    #[test]
    fn the_survey_refuses_a_checkout_mid_rebase_and_reads_where_it_comes_from() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        repo(&app);
        git(
            &app,
            &["remote", "add", "origin", "https://github.com/acme/app.git"],
        );
        git(
            &app,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat",
                ".claude/worktrees/fix",
            ],
        );
        let wt = app.join(".claude/worktrees/fix");
        std::fs::write(wt.join("new.txt"), "12345").unwrap();
        let cfg = tmp.path().join("profile");
        let places = SurveyPlaces {
            job: None,
            deploy: None,
            cfg: &cfg,
        };
        let c = SurveyCmd {
            session_id: SID.into(),
            ..Default::default()
        };
        let s = survey_checkout(&places, &c, &wt);
        assert_eq!(s.branch.as_deref(), Some("feat"));
        assert_eq!(s.github.as_deref(), Some("acme/app"));
        assert_eq!(s.worktree.as_deref(), Some("fix"));
        // No transcript here: said, blocking.
        assert_eq!(blocking(&s.findings), [CheckKind::Session]);
        assert_eq!(s.estimate, None);
        // The remote's URL is not sent (it may name a path of this machine).
        let v = serde_json::to_value(&s).unwrap();
        assert!(v.get("remote_url").is_none(), "{v}");

        // A transcript: estimated (the new file counted), nothing blocking.
        let proj = cfg.join("projects").join("p");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{SID}.jsonl")), "{}\n").unwrap();
        let s = survey_checkout(&places, &c, &wt);
        assert!(blocking(&s.findings).is_empty(), "{:?}", s.findings);
        let e = s.estimate.unwrap();
        assert!(e.files_bytes >= 5, "{e:?}");
        assert!(e.conversation_bytes >= 3, "{e:?}");
        assert!(e.repo_bytes > 0, "{e:?}");

        // Mid rebase: refused, as the start would.
        let gitdir =
            crate::fleet::git::git_out(&wt, &["rev-parse", "--path-format=absolute", "--git-dir"])
                .unwrap();
        std::fs::create_dir_all(Path::new(gitdir.trim()).join("rebase-merge")).unwrap();
        let s = survey_checkout(&places, &c, &wt);
        let refusal = s.findings.iter().find(|f| f.blocking).unwrap();
        assert_eq!(refusal.kind, CheckKind::Checkout);
        assert!(
            refusal.text.contains("middle of a rebase"),
            "{}",
            refusal.text
        );

        // Not a checkout at all.
        let plain = tmp.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        let s = survey_checkout(&places, &c, &plain);
        assert_eq!(blocking(&s.findings), [CheckKind::Checkout]);
    }

    #[test]
    fn a_whole_tree_survey_measures_it_after_excludes_and_refuses_a_nested_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        repo(&app);
        std::fs::write(
            app.join(".gitignore"),
            "target/
notes/
",
        )
        .unwrap();
        std::fs::create_dir_all(app.join("target")).unwrap();
        std::fs::write(app.join("target/big.bin"), vec![0u8; 50_000]).unwrap();
        std::fs::create_dir_all(app.join("notes")).unwrap();
        std::fs::write(app.join("notes/plan.md"), vec![b'n'; 7_000]).unwrap();
        let cfg = tmp.path().join("profile");
        let proj = cfg.join("projects").join("p");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join(format!("{SID}.jsonl")), "{}\n").unwrap();
        let places = SurveyPlaces {
            job: None,
            deploy: None,
            cfg: &cfg,
        };
        let c = SurveyCmd {
            session_id: SID.into(),
            rsync: true,
            tree: true,
            ..Default::default()
        };
        let s = survey_checkout(&places, &c, &app);
        assert!(blocking(&s.findings).is_empty(), "{:?}", s.findings);
        let e = s.estimate.unwrap();
        // The notes and the tracked files, not the build output.
        assert!(
            (7_000..50_000).contains(&e.files_bytes),
            "{}",
            e.files_bytes
        );
        // An env file: its keys from Deploy, said; refused when Deploy lacks one.
        std::fs::write(app.join(".gitignore"), "target/\nnotes/\n.env\n").unwrap();
        std::fs::write(app.join(".env"), "API_KEY=VALUE-A-FAKE\n").unwrap();
        let s = survey_checkout(&places, &c, &app);
        let note = s
            .findings
            .iter()
            .find(|f| f.text.contains("env files"))
            .unwrap();
        assert!(!note.blocking);
        assert!(note.text.contains(".env (API_KEY)"), "{}", note.text);
        let empty: super::super::DeployRead = std::sync::Arc::new(|| {
            Ok(crate::secrets::Entries {
                keys: crate::secrets::Keys::default(),
                files: Default::default(),
            })
        });
        let with_deploy = SurveyPlaces {
            deploy: Some(&empty),
            ..places
        };
        let s = survey_checkout(&with_deploy, &c, &app);
        let refusal = s.findings.iter().find(|f| f.blocking).unwrap();
        assert!(
            refusal.text.contains(".env: API_KEY (missing)"),
            "{}",
            refusal.text
        );
        assert!(!refusal.text.contains("VALUE-"), "{}", refusal.text);
        std::fs::remove_file(app.join(".env")).unwrap();
        let inner = app.join("vendored");
        repo(&inner);
        let s = survey_checkout(&places, &c, &app);
        let refusal = s.findings.iter().find(|f| f.blocking).unwrap();
        assert_eq!(refusal.kind, CheckKind::Checkout);
        assert!(refusal.text.contains("other checkout"), "{}", refusal.text);
    }
}
