//! Actions on this machine's sessions: start one in the background, stop, remove, pin, rename,
//! reorder and reply to it.

use std::path::Path;

use anyhow::{bail, Result};

use super::at_prompt::Guard;
use super::jobfiles::valid_job_id;
use super::lost::{Turn, Woke};
use super::reply::{Delivery, ForDialog, Target, Words};
use super::ClaudeCli;

/// How the error of a reply begins that is with the session, which did not start: it goes when that
/// next does.
pub const REPLY_QUEUED: &str = "the reply is queued";

/// How long a quick reply waits for a stopped session to restart before answering.
pub(super) const RESTART_WAIT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(300)
} else {
    std::time::Duration::from_secs(10)
};
/// How long a reply may take on this machine, from the command's start to its answer: waiting
/// for a rewind's lock, finding the job, the service's retries while the session starts, and the
/// wait for a restart. Kept under the fleet server's wait for a command's answer
/// (`fleet::server::Settings::command_wait`, a minute), so a view never times out on a reply
/// that is still being delivered (and sends it twice when it tries again).
pub const REPLY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(50);

/// How often a reply tries a session that is being started.
const STARTING_POLL: std::time::Duration = std::time::Duration::from_millis(200);

/// How long after the start ended, while a message still waits for the session. Not for as long as that
/// one does: it waits in turn for whoever has the session's lock, which the reply does.
const SETTLE: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(300)
} else {
    std::time::Duration::from_secs(3)
};

/// How long a message to a sleeping session waits for a rewind or reply that has the session.
const WAKE_LOCK_WAIT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(300)
} else {
    std::time::Duration::from_secs(15)
};

/// A session a message is about to be written to ([`ClaudeCli::wake_session`]). While this is
/// kept the session counts as restarting, so nothing stops, moves or removes it between its start
/// and the message; when it is dropped it counts as just replied to, for the same reason, until
/// its turn shows.
pub struct Woken {
    pub job_id: String,
    /// Its start, when this began one: done once `claude respawn` answered, a moment before the
    /// session is up.
    pub restart: Option<tokio::task::JoinHandle<Result<()>>>,
    key: String,
    _marked: super::lock::Restarting,
}

impl Woken {
    /// Whether it is still being started, by this wake or by something else (a reply's restart,
    /// a respawn, a rewind).
    pub fn starting(&self) -> bool {
        self.restart.is_some() || super::lock::busy_with_another(&self.key)
    }
}

impl Woken {
    pub(crate) fn new(job_id: &str, key: &str) -> Woken {
        super::model::note_message(key);
        Woken {
            job_id: job_id.to_owned(),
            restart: None,
            key: key.to_owned(),
            _marked: super::lock::held(key),
        }
    }
}

impl Drop for Woken {
    fn drop(&mut self) {
        super::model::note_message(&self.key);
    }
}

/// What a reply's log line says about it.
#[derive(Default)]
struct ReplyTiming {
    lock: Option<std::time::Duration>,
    lookup: Option<std::time::Duration>,
    lookup_via: &'static str,
    service: Option<std::time::Duration>,
    trace: super::reply::Trace,
    path: &'static str,
    woke: Option<(Woke, Turn)>,
}

/// How long a restart may take before it is given up (the reply stays queued).
pub(super) const RESTART_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// How long a dispatch waits for its new job to appear in `claude agents`, and how often it looks.
const LIST_WAIT: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(2)
} else {
    std::time::Duration::from_secs(5)
};
const LIST_RETRY: std::time::Duration = std::time::Duration::from_millis(250);
/// How long a dispatch looks for the new session in its job's `state.json` (which `claude --bg`
/// writes before it returns) before it falls back to listing.
const STATE_WAIT: std::time::Duration = std::time::Duration::from_millis(300);
const STATE_RETRY: std::time::Duration = std::time::Duration::from_millis(25);

/// Approves the servers of the repo's `.mcp.json` for a session the agent starts. Without it a
/// server nobody approved in that checkout blocks the new session on a dialog before it reads its
/// prompt, on a machine where nobody sees it. Only a trusted folder's session starts at all, and
/// trust already lets the repo's hooks run. A server declined for the repo
/// (`disabledMcpjsonServers`) stays off, and Claude Code keeps the flag when it restarts the
/// session. One started without it gets it at its next restart ([`ClaudeCli::respawn`]).
pub(super) const APPROVE_PROJECT_MCP: &str = r#"--settings={"enableAllProjectMcpServers":true}"#;

#[derive(Clone, Debug, PartialEq)]
pub struct Dispatched {
    pub job_id: String,
    pub session_id: String,
    /// The new session's row, read from its job file; `None` when it was found by listing.
    pub session: Option<crate::fleet::proto::SessionInfo>,
}

impl ClaudeCli {
    /// Start a background session in `repo_dir` and resolve its session id.
    pub async fn dispatch(&self, repo_dir: &Path, name: &str, prompt: &str) -> Result<Dispatched> {
        self.dispatch_with_model(repo_dir, name, prompt, None, None)
            .await
    }

    /// [`Self::dispatch`] on `model` (`opus`, `sonnet`, `haiku` or a model id) and at `effort`
    /// (`low` … `max`) when given.
    pub async fn dispatch_with_model(
        &self,
        repo_dir: &Path,
        name: &str,
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Dispatched> {
        self.dispatch_as(repo_dir, name, prompt, model, effort, None)
            .await
    }

    /// [`Self::dispatch_with_model`], with the flags of one that can only read
    /// ([`super::read_only::flags`]) when given.
    pub async fn dispatch_as(
        &self,
        repo_dir: &Path,
        name: &str,
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
        read_only: Option<Vec<String>>,
    ) -> Result<Dispatched> {
        let name = format!("--name={}", dispatch_name(name));
        if prompt.trim().is_empty() {
            bail!("a prompt cannot be empty");
        }
        let mut args = vec!["--bg", name.as_str()];
        let model = model
            .filter(|m| !m.is_empty())
            .map(|m| format!("--model={m}"));
        if let Some(m) = &model {
            if !valid_model(&m["--model=".len()..]) {
                bail!("invalid model name {:?}", &m["--model=".len()..]);
            }
            args.push(m);
        }
        let effort = effort
            .filter(|e| !e.is_empty() && *e != "default")
            .map(|e| format!("--effort={e}"));
        if let Some(e) = &effort {
            if !crate::fleet::proto::valid_effort(&e["--effort=".len()..]) {
                bail!("invalid effort {:?}", &e["--effort=".len()..]);
            }
            args.push(e);
        }
        match &read_only {
            Some(only) => args.extend(only.iter().map(String::as_str)),
            None => args.push(APPROVE_PROJECT_MCP),
        }
        args.extend(["--", prompt]);
        let out = self.run(&args, Some(repo_dir)).await?;
        let Some(job_id) = parse_backgrounded(&out) else {
            bail!("could not find the job id in claude --bg output");
        };
        if let Some(only) = read_only {
            let (dir, job) = (self.resolved_config_dir(), job_id.clone());
            let note = move || super::jobfiles::note_read_only(&dir, &job, Some(&only));
            if let Err(e) = tokio::task::spawn_blocking(note).await? {
                tracing::warn!(job = %job_id, "a session started to only read is so by its flags alone: {e:#}");
            }
        }
        if let Some(row) = self.started_row(&job_id).await {
            return Ok(Dispatched {
                job_id,
                session_id: row.session_id.clone(),
                session: Some(row),
            });
        }
        let session_id = self.job_id_session(&job_id).await?;
        Ok(Dispatched {
            job_id,
            session_id,
            session: None,
        })
    }

    /// Start the stopped session `session_id` again as a background job in `dir` (a session
    /// moved here: its transcript was put in this profile first), named `name`, on `model` when
    /// given, with `prompt` as its next message. Claude Code keeps the session's ids for a
    /// resume of a session it has no job for, so the job must be the session id's first eight
    /// characters; any other job is a copy with new ids, which is stopped and removed again and
    /// makes this an error.
    pub async fn resume_bg(
        &self,
        dir: &Path,
        session_id: &str,
        name: &str,
        model: Option<&str>,
        effort: Option<&str>,
        prompt: &str,
    ) -> Result<Dispatched> {
        if !valid_job_id(session_id) || session_id.len() < 8 {
            bail!("not a session id");
        }
        if prompt.trim().is_empty() {
            bail!("a prompt cannot be empty");
        }
        let name = format!("--name={}", dispatch_name(name));
        let mut args = vec!["--bg", "--resume", session_id, name.as_str()];
        let model = model
            .filter(|m| !m.is_empty())
            .map(|m| format!("--model={m}"));
        if let Some(m) = &model {
            if !valid_model(&m["--model=".len()..]) {
                bail!("invalid model name {:?}", &m["--model=".len()..]);
            }
            args.push(m);
        }
        let effort = effort
            .filter(|e| !e.is_empty())
            .map(|e| format!("--effort={e}"));
        if let Some(e) = &effort {
            let v = &e["--effort=".len()..];
            if v.len() > 20 || !v.chars().all(|c| c.is_ascii_alphanumeric()) {
                bail!("invalid effort {v:?}");
            }
            args.push(e);
        }
        args.extend([APPROVE_PROJECT_MCP, "--", prompt]);
        // None that can only read is moved: a note of an earlier stay here says nothing about it.
        super::jobfiles::note_read_only(&self.resolved_config_dir(), &session_id[..8], None)?;
        let out = self.run(&args, Some(dir)).await?;
        let Some(job_id) = parse_backgrounded(&out) else {
            bail!(
                "could not find the job id in claude --bg output: {}",
                crate::fleet::agent::moves::said("", &out)
            );
        };
        if job_id != session_id[..8] {
            let stopped = self.stop(&job_id).await.and(self.remove(&job_id).await);
            let what = if stopped.is_ok() {
                "it was stopped and removed"
            } else {
                "it could not be stopped and removed: remove it by hand"
            };
            bail!(
                "Claude Code started a copy of the session (job {job_id}) instead of resuming \
                 it; {what}"
            );
        }
        let session = self.started_row(&job_id).await;
        Ok(Dispatched {
            job_id,
            session_id: session_id.to_owned(),
            session,
        })
    }

    /// `claude rm <job>`; when Claude Code refuses because the job's worktree has commits on no
    /// remote and names the `--discard-unpushed` value that removes it anyway, again with that
    /// value. Only for a job whose commits are kept elsewhere (a moved session's source, once
    /// its moved ref holds them).
    pub async fn remove_discarding(&self, job_id: &str) -> Result<()> {
        if !valid_job_id(job_id) {
            bail!("invalid job id");
        }
        let first = self
            .run_capture(&["rm", job_id], None, super::CLI_TIMEOUT)
            .await?;
        if first.status.success() {
            return Ok(());
        }
        let said = format!("{}\n{}", first.stderr, first.stdout);
        match discard_value(&said) {
            Some(v) => self
                .run(&["rm", job_id, "--discard-unpushed", &v], None)
                .await
                .map(drop),
            // Its refusal may be on stdout (`kept <id> — …`): the first line said, either way.
            None => bail!(
                "claude rm failed ({}): {}",
                first.status,
                said.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("")
            ),
        }
    }

    /// The new job's row from its `state.json`, looked for up to [`STATE_WAIT`]: no `claude
    /// agents` listing (which scans every session) in the way of a new session.
    async fn started_row(&self, job_id: &str) -> Option<crate::fleet::proto::SessionInfo> {
        let deadline = tokio::time::Instant::now() + STATE_WAIT;
        loop {
            let (dir, job, prs) = (
                self.resolved_config_dir(),
                job_id.to_owned(),
                self.prs.clone(),
            );
            let row = tokio::task::spawn_blocking(move || {
                let mut row = super::list::started_row(&dir, &job)?;
                row.project = prs.project_of(&row.project_dir);
                Some(row)
            })
            .await
            .ok()
            .flatten();
            if row.is_some() || tokio::time::Instant::now() + STATE_RETRY > deadline {
                return row;
            }
            tokio::time::sleep(STATE_RETRY).await;
        }
    }

    /// `claude respawn <job>`, for up to [`RESTART_TIMEOUT`]. A session started without
    /// [`APPROVE_PROJECT_MCP`] (by hand, or by an older pooltime) gets it first: a server its
    /// repo's `.mcp.json` gained since would hold the restarted session on Claude Code's dialog. One
    /// whose worktree is gone goes on in its project's folder ([`Self::leave_gone_folder`]). One that can
    /// only read doesn't start without its flags for that.
    pub(super) async fn respawn(&self, job_id: &str) -> Result<()> {
        self.leave_gone_folder(job_id).await?;
        self.before_start(job_id).await?;
        let (dir, job) = (self.resolved_config_dir(), job_id.to_owned());
        let patched = tokio::task::spawn_blocking(move || {
            super::jobfiles::approve_project_mcp(&dir, &job).map(drop)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        if let Err(e) = patched {
            tracing::debug!(job = %job_id, "restart flags not changed: {e:#}");
        }
        self.run_for(&["respawn", job_id], None, RESTART_TIMEOUT)
            .await
            .map(drop)
    }

    /// [`super::jobfiles::leave_gone_folder`], off the async workers: what every start of a job that
    /// was there before needs first.
    pub(crate) async fn leave_gone_folder(
        &self,
        job_id: &str,
    ) -> Result<Option<std::path::PathBuf>> {
        let (dir, job) = (self.resolved_config_dir(), job_id.to_owned());
        let left =
            tokio::task::spawn_blocking(move || super::jobfiles::leave_gone_folder(&dir, &job));
        let left = left.await??;
        if left.is_some() {
            tracing::info!(job = %job_id, "its worktree is gone; it goes on in its project's folder");
        }
        Ok(left)
    }

    pub async fn stop(&self, job_id: &str) -> Result<()> {
        super::refresh::stopping(&self.resolved_config_dir(), job_id);
        self.job_command("stop", job_id).await
    }

    pub async fn remove(&self, job_id: &str) -> Result<()> {
        self.job_command("rm", job_id).await
    }

    /// The id `session_id` is reported under ([`super::peek::canonical_session`]); itself when no
    /// job file here names it. Session locks key on it, so a command naming a resumed session by
    /// another of its ids waits for the same rewind.
    pub(crate) async fn canonical_id(&self, session_id: &str) -> String {
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        tokio::task::spawn_blocking(move || super::peek::canonical_session(&dir, &sid))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| session_id.to_owned())
    }

    pub async fn stop_session(&self, session_id: &str) -> Result<()> {
        let canonical = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &canonical])?;
        let _turn = super::lock::wait(&canonical).await?;
        let job_id = self.job_id_for_session(session_id).await?;
        // First, so that nothing starts it again behind the stop.
        let (dir, job) = (self.resolved_config_dir(), job_id.clone());
        tokio::task::spawn_blocking(move || super::jobfiles::set_stopped(&dir, &job)).await?;
        self.stop(&job_id).await
    }

    pub async fn remove_session(&self, session_id: &str) -> Result<()> {
        let canonical = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &canonical])?;
        let _turn = super::lock::wait(&canonical).await?;
        let job_id = self.job_id_for_session(session_id).await?;
        self.remove(&job_id).await
    }

    /// [`ClaudeCli::remove_session`], only if the session is finished now and has been since
    /// `finished_at`: one woken up, or sent a message, since whoever asked last looked stays.
    /// `Some`: why Claude Code itself refused.
    pub async fn remove_finished_session(
        &self,
        session_id: &str,
        finished_at: u64,
    ) -> Result<Option<String>> {
        let not_finished = || anyhow::anyhow!(crate::fleet::proto::NOT_FINISHED);
        let canonical = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &canonical])?;
        let _turn = super::lock::wait(&canonical).await?;
        // A move may have begun while this waited.
        super::lock::refuse_if_moving(&[session_id, &canonical])?;
        // A reply's restart outlives its hold on the lock, and the turn a message starts takes a
        // moment to show.
        if super::lock::is_restarting(&canonical) || super::model::replied_lately(&[&canonical]) {
            return Err(not_finished());
        }
        let rows = self.list_without_prs().await?;
        let row = rows
            .iter()
            .find(|r| r.session_id == canonical || r.session_id == session_id)
            .filter(|r| r.finished() && !r.pinned && r.finished_at == Some(finished_at))
            .ok_or_else(not_finished)?;
        if !valid_job_id(&row.job_id) {
            bail!("invalid job id");
        }
        let (dir, job_id) = (self.resolved_config_dir(), row.job_id.clone());
        let job = tokio::task::spawn_blocking(move || super::state::read(&dir, &job_id)).await?;
        if job.is_some_and(|j| j.queued_prompt) {
            return Err(not_finished());
        }
        let out = self
            .run_capture(&["rm", &row.job_id], None, super::CLI_TIMEOUT)
            .await?;
        let said = || crate::fleet::agent::moves::said(&out.stderr, &out.stdout);
        Ok((!out.status.success()).then(said))
    }

    /// Pin or unpin the session's job in Claude Code's `jobs/pins.json`.
    pub async fn pin_session(&self, session_id: &str, pinned: bool) -> Result<()> {
        let job_id = self.job_id_for_session(session_id).await?;
        if !valid_job_id(&job_id) {
            bail!("invalid job id");
        }
        let dir = self.resolved_config_dir();
        tokio::task::spawn_blocking(move || super::keep::set_by_user(&dir, &job_id, pinned))
            .await??;
        Ok(())
    }

    /// Rename the session in its `state.json`, as Claude Code's own rename does.
    pub async fn rename_session(&self, session_id: &str, name: &str) -> Result<()> {
        let name = session_name(name)?;
        let job_id = self.job_id_for_session(session_id).await?;
        let (dir, name) = (self.resolved_config_dir(), name.to_owned());
        tokio::task::spawn_blocking(move || super::jobfiles::rename(&dir, &job_id, &name))
            .await??;
        Ok(())
    }

    /// Set the session's `stateOrder` stamp (sessions list highest first inside a group).
    pub async fn set_session_order(&self, session_id: &str, order: u64) -> Result<()> {
        let job_id = self.job_id_for_session(session_id).await?;
        let dir = self.resolved_config_dir();
        tokio::task::spawn_blocking(move || super::jobfiles::set_order(&dir, &job_id, order))
            .await??;
        Ok(())
    }

    /// Move a pinned session to position `to` of the pin list.
    pub async fn move_pin(&self, session_id: &str, to: u32) -> Result<()> {
        let job_id = self.job_id_for_session(session_id).await?;
        if !valid_job_id(&job_id) {
            bail!("invalid job id");
        }
        let dir = self.resolved_config_dir();
        tokio::task::spawn_blocking(move || super::keep::move_to(&dir, &job_id, to as usize))
            .await??;
        Ok(())
    }

    /// Send `text` to the session as the user's next message, through Claude Code's background
    /// service like the agents view's peek reply. A session that is not running (or a service
    /// that is down) gets the text queued as its next prompt and is restarted to deliver it.
    pub async fn reply_session(&self, session_id: &str, text: &str) -> Result<()> {
        self.reply_session_within(session_id, text, None, false, REPLY_DEADLINE)
            .await
    }

    /// [`Self::reply_session`], for a caller that looks itself whether the session read it, and sends it
    /// again if not ([`super::lost`]).
    pub(crate) async fn reply_unseen(&self, session_id: &str, text: &str) -> Result<()> {
        self.reply_logged(session_id, (text, None, false), REPLY_DEADLINE)
            .await
            .0
    }

    /// [`Self::reply_session`], for the open dialog with this id alone (empty: for none). With
    /// another one open right before it is sent, or one at all, it is refused with
    /// [`MOVED_ON`](crate::fleet::proto::MOVED_ON).
    pub async fn reply_to_dialog(
        &self,
        session_id: &str,
        text: &str,
        dialog: Option<&str>,
    ) -> Result<()> {
        self.reply_session_within(
            session_id,
            text,
            dialog.map(Into::into),
            false,
            REPLY_DEADLINE,
        )
        .await
    }

    /// [`Self::reply_session`], into the process the session has or not at all: one that was stopped,
    /// also while this waited for its turn, is not started. Nor does it go while a dialog or a permission
    /// prompt is open there, whose answer it could be taken for.
    pub(crate) async fn reply_if_running(&self, session_id: &str, text: &str) -> Result<()> {
        let only = Target {
            id: "",
            or_nowhere: true,
        };
        self.reply_session_within(session_id, text, Some(only), true, REPLY_DEADLINE)
            .await
    }

    /// The owner's words, of whose [`REPLY_DEADLINE`] some is gone already: as
    /// [`Self::reply_to_dialog`], and refused with [`AT_PROMPT`](crate::fleet::proto::AT_PROMPT) while
    /// a permission prompt is open there.
    pub(crate) async fn reply_with(
        &self,
        session_id: &str,
        text: &str,
        dialog: Option<Target<'_>>,
        left: std::time::Duration,
    ) -> Result<()> {
        self.reply_session_within(session_id, text, dialog, true, left)
            .await
    }

    /// [`Self::reply_session`], answering within `budget`. One that wakes the session is looked after
    /// until that has read it ([`super::lost`]).
    pub(super) async fn reply_session_within(
        &self,
        session_id: &str,
        text: &str,
        dialog: Option<Target<'_>>,
        guarded: bool,
        budget: std::time::Duration,
    ) -> Result<()> {
        let said = (text, dialog, guarded);
        let (res, woke) = self.reply_logged(session_id, said, budget).await;
        if let Some((woke, turn)) = woke {
            self.see_it_read(woke, turn);
        }
        res
    }

    /// Logs one line per reply: how long each step took, what the service answered to each request, and
    /// how it ended (never the text). With what it started the session for, if it did.
    async fn reply_logged(
        &self,
        session_id: &str,
        said: (&str, Option<Target<'_>>, bool),
        budget: std::time::Duration,
    ) -> (Result<()>, Option<(Woke, Turn)>) {
        if said.0.trim().is_empty() {
            return (Err(anyhow::anyhow!("a reply cannot be empty")), None);
        }
        let started = tokio::time::Instant::now();
        let mut timing = ReplyTiming::default();
        let res = self
            .reply_timed(session_id, said, started + budget, &mut timing)
            .await;
        let ms = |d: Option<std::time::Duration>| {
            d.map_or_else(|| "-".to_owned(), |d| d.as_millis().to_string())
        };
        tracing::info!(
            session = %session_id,
            path = if res.is_err() { "failed" } else { timing.path },
            lock_ms = %ms(timing.lock),
            lookup_ms = %ms(timing.lookup),
            lookup = timing.lookup_via,
            service_ms = %ms(timing.service),
            codes = %timing.trace.summary(),
            total_ms = started.elapsed().as_millis() as u64,
            "reply"
        );
        (res, timing.woke)
    }

    async fn reply_timed(
        &self,
        session_id: &str,
        (text, dialog, guarded): (&str, Option<Target<'_>>, bool),
        deadline: tokio::time::Instant,
        timing: &mut ReplyTiming,
    ) -> Result<()> {
        let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
        // Not while a rewind has the session stopped: the reply would wake it before the cut.
        let step = tokio::time::Instant::now();
        let key = self.canonical_id(session_id).await;
        // Not once a move stopped it: waking it would leave two copies.
        super::lock::refuse_reply_if_stopped(&[session_id, &key])?;
        let _turn = super::lock::wait_for(&key, super::lock::WAIT.min(left())).await?;
        // Again with the lock: a move may have stopped it while this reply waited its turn.
        super::lock::refuse_reply_if_stopped(&[session_id, &key])?;
        timing.lock = Some(step.elapsed());
        // The job from its files (no `claude` to start, nothing asked of the service), else from
        // the listing.
        let step = tokio::time::Instant::now();
        let dir = self.resolved_config_dir();
        let (d, sid) = (dir.clone(), session_id.to_owned());
        let from_files =
            tokio::task::spawn_blocking(move || super::peek::job_for_session(&d, &sid))
                .await
                .ok()
                .flatten()
                .filter(|j| valid_job_id(j));
        timing.lookup_via = if from_files.is_some() {
            "files"
        } else {
            "listing"
        };
        let mut job_id = match from_files.clone() {
            Some(j) => j,
            None => self.listed_job(session_id, left()).await?,
        };
        timing.lookup = Some(step.elapsed());
        if !valid_job_id(&job_id) {
            bail!("invalid job id");
        }
        let step = tokio::time::Instant::now();
        let mut only = dialog.map(|to| ForDialog {
            config_dir: dir.clone(),
            session_id: session_id.to_owned(),
            job_id: job_id.clone(),
            id: to.id.to_owned(),
            or_nowhere: to.or_nowhere,
        });
        let mut guard = guarded.then(|| Guard {
            config_dir: dir.clone(),
            session_id: session_id.to_owned(),
            job_id: job_id.clone(),
        });
        // Looked at before each try: a start that ends during one may have brought it up.
        let mut started = tokio::time::Instant::now();
        let mut on_its_way = || {
            if super::lock::is_starting(&key) {
                started = tokio::time::Instant::now();
                return true;
            }
            super::lock::is_restarting(&key) && started.elapsed() < SETTLE
        };
        let mut starting = on_its_way();
        let mut delivery = self
            .deliver(
                &dir,
                &job_id,
                Words {
                    text,
                    only: only.as_ref(),
                    guard: guard.as_ref(),
                },
                deadline,
                &mut timing.trace,
            )
            .await;
        // Not running per the job files: make sure of the job with the listing before queueing
        // and restarting (a leftover job folder could name the session too).
        if from_files.is_some() && matches!(delivery, Delivery::NotRunning) {
            let listed = self.listed_job(session_id, left()).await?;
            if listed != job_id && valid_job_id(&listed) {
                timing.lookup_via = "files, then listing";
                job_id = listed;
                if let Some(d) = &mut only {
                    d.job_id.clone_from(&job_id);
                }
                if let Some(g) = &mut guard {
                    g.job_id.clone_from(&job_id);
                }
                delivery = self
                    .deliver(
                        &dir,
                        &job_id,
                        Words {
                            text,
                            only: only.as_ref(),
                            guard: guard.as_ref(),
                        },
                        deadline,
                        &mut timing.trace,
                    )
                    .await;
            }
        }
        // Something starts it now (a message, a model change, the reply before this one). Claude Code
        // clears what is queued for a session as it starts it, so what is queued meanwhile is lost: this
        // waits until the session takes it.
        while starting
            && matches!(delivery, Delivery::NotRunning | Delivery::Unreachable(_))
            && !dialog.is_some_and(|to| to.or_nowhere)
        {
            // What a start of its own needs, should that one fail.
            if left() <= RESTART_WAIT {
                bail!(super::lock::RESTARTING_NOW);
            }
            tokio::time::sleep(STARTING_POLL).await;
            starting = on_its_way();
            let words = Words {
                text,
                only: only.as_ref(),
                guard: guard.as_ref(),
            };
            delivery = self
                .deliver(&dir, &job_id, words, deadline, &mut timing.trace)
                .await;
        }
        timing.service = Some(step.elapsed());
        match delivery {
            Delivery::Sent => {
                timing.path = "sent";
                super::model::note_reply(&key);
                Ok(())
            }
            Delivery::Failed(e) => {
                if e.contains(super::reply::REPLY_UNSURE) {
                    super::lost::newer(&key);
                }
                bail!("could not send the reply: {e}")
            }
            Delivery::MovedOn => bail!(crate::fleet::proto::MOVED_ON),
            Delivery::AtPrompt => bail!(crate::fleet::proto::AT_PROMPT),
            Delivery::NotRunning | Delivery::Unreachable(_)
                if dialog.is_some_and(|to| to.or_nowhere) =>
            {
                bail!("the session does not run")
            }
            missed @ (Delivery::NotRunning | Delivery::Unreachable(_)) => {
                if let Some(d) = &only {
                    if !d.open().await {
                        bail!(crate::fleet::proto::MOVED_ON);
                    }
                }
                // It may have started meanwhile.
                if let Some(g) = &guard {
                    if !self.guard_clear(g).await {
                        bail!(crate::fleet::proto::AT_PROMPT);
                    }
                }
                // Before it is kept for the session: one that no start can help is not sent.
                self.leave_gone_folder(&job_id).await?;
                timing.path = "restart";
                super::model::note_reply(&key);
                let (d, j, t) = (dir.clone(), job_id.clone(), text.to_owned());
                let since = crate::util::now_ms();
                let queued = tokio::task::spawn_blocking(move || {
                    super::jobfiles::queue_prompt(&d, &j, &t)?;
                    // With what waited there before: the session reads all of it as one message.
                    let state = super::peek::read_state(&d, &j);
                    let queued = state.as_ref().and_then(|s| s.get("queuedPrompt")?.as_str());
                    anyhow::Ok(queued.unwrap_or(&t).to_owned())
                })
                .await??;
                let woke = Woke {
                    session_id: session_id.to_owned(),
                    key: key.clone(),
                    job_id: job_id.clone(),
                    text: queued,
                    since,
                };
                let turn = Turn::new(&woke);
                timing.woke = Some((woke, turn));
                self.restart_to_deliver(
                    &key,
                    &job_id,
                    &format!("{missed:?}"),
                    RESTART_WAIT.min(left()),
                )
                .await
            }
        }
    }

    /// The session's job per `claude agents`, within `wait`.
    async fn listed_job(&self, session_id: &str, wait: std::time::Duration) -> Result<String> {
        tokio::time::timeout(wait, self.job_id_for_session(session_id))
            .await
            .map_err(|_| anyhow::anyhow!("finding the session took too long"))?
    }

    /// Restart a session so it sends its queued prompt. A session with a long conversation can
    /// take a while to come back, so after [`RESTART_WAIT`] the restart carries on in the
    /// background (up to [`RESTART_TIMEOUT`]) and the reply counts as sent.
    ///
    /// The session (lock key `key`) is marked as restarting until the restart ends, also when
    /// it carries on in the background ([`super::lock::restarting`]): a move's stop waits for
    /// that, so it never finds the session stopped and then sees it come back. The session's
    /// lock itself is let go when the reply answers, so other replies are not held up.
    async fn restart_to_deliver(
        &self,
        key: &str,
        job_id: &str,
        why: &str,
        wait: std::time::Duration,
    ) -> Result<()> {
        let (cli, job, why) = (self.clone(), job_id.to_owned(), why.to_owned());
        let started = std::time::Instant::now();
        // Marked before the reply lets the lock go.
        let marked = super::lock::restarting(key);
        let restart = tokio::spawn(async move {
            let _marked = marked;
            let res = cli.respawn(&job).await;
            match &res {
                Ok(()) => {
                    tracing::info!(job = %job, reason = %why, took = ?started.elapsed(), "restarted a session to deliver a reply")
                }
                Err(e) => {
                    tracing::warn!(job = %job, reason = %why, took = ?started.elapsed(), error = %format!("{e:#}"), "a session did not restart; its reply is sent when it next starts")
                }
            }
            res
        });
        match tokio::time::timeout(wait, restart).await {
            // Why is in the log: its user reads this.
            Ok(done) => done.map_err(Into::into).flatten().map_err(|_| {
                anyhow::anyhow!(
                    "{REPLY_QUEUED}: the session could not be started. Open it in pooltime view to \
                     see why; it gets the reply when it starts"
                )
            }),
            // Still restarting; it delivers the reply when it is up.
            Err(_) => Ok(()),
        }
    }

    /// Make sure the background session `session_id` (any id it goes by) has a process, starting it
    /// again with its conversation when it sleeps, for a message about to be written to it. Nothing
    /// is queued: the caller delivers, and keeps the answer until it has ([`Woken`]). A session
    /// that runs, or is being restarted already, is left alone. `None` when there is none to wake:
    /// no job here is that session, or a move has it stopped (waking it would leave two copies).
    pub async fn wake_session(&self, session_id: &str) -> Result<Option<Woken>> {
        self.wake(session_id, false).await
    }

    /// [`ClaudeCli::wake_session`], but not one that somebody stopped: fails for that.
    pub async fn wake_unless_stopped(&self, session_id: &str) -> Result<Option<Woken>> {
        self.wake(session_id, true).await
    }

    async fn wake(&self, session_id: &str, unless_stopped: bool) -> Result<Option<Woken>> {
        let key = self.canonical_id(session_id).await;
        let moved = || super::lock::refuse_reply_if_stopped(&[session_id, &key]).is_err();
        if moved() {
            return Ok(None);
        }
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let found = tokio::task::spawn_blocking(move || super::peek::job_for_session(&dir, &sid));
        let Some(job_id) = found.await?.filter(|j| valid_job_id(j)) else {
            return Ok(None);
        };
        // Held that long by a rewind or a respawn: it is on its way back ([`Woken::starting`]).
        let turn = super::lock::wait_for(&key, WAKE_LOCK_WAIT).await;
        // A move may have stopped it while this waited.
        if moved() {
            return Ok(None);
        }
        let busy = turn.is_err() || super::lock::is_restarting(&key);
        // Marked before the lock goes.
        let mut woken = Woken::new(&job_id, &key);
        if busy {
            return Ok(Some(woken));
        }
        let running = match self.job_present(&job_id).await {
            Some(p) => p,
            // The service is down (it stops with its last session) or can't say.
            None => self.session_row(session_id).await?.1,
        };
        if running {
            return Ok(Some(woken));
        }
        // Its file says so from the moment it was stopped, and nothing changes that under the lock.
        let job = super::state::read(&self.resolved_config_dir(), &job_id);
        if unless_stopped && job.and_then(|j| j.state).as_deref() == Some("stopped") {
            bail!("{STAYS_STOPPED}");
        }
        let (cli, job) = (self.clone(), job_id);
        let started = std::time::Instant::now();
        // It carries on if the caller gives up, marked by itself.
        let marked = super::lock::restarting(&key);
        woken.restart = Some(tokio::spawn(async move {
            let _marked = marked;
            let res = cli.respawn(&job).await;
            match &res {
                Ok(()) => {
                    tracing::info!(job = %job, took = ?started.elapsed(), "woke a session for a message")
                }
                Err(e) => {
                    tracing::warn!(job = %job, took = ?started.elapsed(), error = %format!("{e:#}"), "a sleeping session did not start for a message")
                }
            }
            res
        }));
        Ok(Some(woken))
    }

    async fn job_command(&self, verb: &str, job_id: &str) -> Result<()> {
        if !valid_job_id(job_id) {
            bail!("invalid job id");
        }
        self.run(&[verb, job_id], None).await.map(drop)
    }

    /// The session id of a job `claude --bg` just started. The job can take a moment to show up
    /// in `claude agents`, so the listing is retried for up to [`LIST_WAIT`].
    async fn job_id_session(&self, job_id: &str) -> Result<String> {
        let deadline = tokio::time::Instant::now() + LIST_WAIT;
        loop {
            if let Some(id) = self.session_for_job(job_id).await? {
                return Ok(id);
            }
            if tokio::time::Instant::now() + LIST_RETRY > deadline {
                bail!("new job {job_id} is not in claude agents yet");
            }
            tokio::time::sleep(LIST_RETRY).await;
        }
    }
}

/// Why pooltime's own words don't start a session.
pub const STAYS_STOPPED: &str = "it was stopped, and only its user starts it again";

/// Longest session name accepted, in characters.
pub const MAX_NAME: usize = 200;

/// A session name as given to `claude --bg --name=` or a rename: trimmed, not empty, no control
/// characters, not starting with `-`, at most [`MAX_NAME`] characters.
pub fn session_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("a session name cannot be empty");
    }
    if name.chars().any(char::is_control) {
        bail!("a session name cannot contain control characters");
    }
    if name.starts_with('-') {
        bail!("a session name cannot start with '-'");
    }
    if name.chars().count() > MAX_NAME {
        bail!("a session name can have at most {MAX_NAME} characters");
    }
    Ok(name.to_owned())
}

/// The name a new session gets from whatever a caller sent (a view derives it from the prompt's
/// first words): control characters and leading `-` dropped, at most [`MAX_NAME`] characters,
/// `task` when nothing is left. It is passed as `--name=…` besides.
pub fn dispatch_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.trim().trim_start_matches(['-', ' ']).trim();
    let clean: String = clean.chars().take(MAX_NAME).collect();
    if clean.is_empty() {
        "task".into()
    } else {
        clean
    }
}

/// A model alias or id: letters, digits and `.-_[]`, not starting with `-`.
pub fn valid_model(m: &str) -> bool {
    m.len() <= 100
        && m.starts_with(|c: char| c.is_ascii_alphanumeric())
        && m.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_[]".contains(c))
}

/// The value Claude Code's `rm` names after `--discard-unpushed` when it refuses (`… run again
/// with --discard-unpushed 3f2a… to remove it anyway`): letters, digits and `._:-` only.
pub fn discard_value(said: &str) -> Option<String> {
    const FLAG: &str = "--discard-unpushed";
    let at = said.find(FLAG)? + FLAG.len();
    let rest = said[at..].trim_start_matches(['=', ' ', '\t']);
    let v: String = rest
        .chars()
        .skip_while(|c| matches!(c, '"' | '\'' | '`'))
        .take_while(|c| c.is_ascii_alphanumeric() || "._:-".contains(*c))
        .collect();
    let v = v.trim_end_matches(['.', ':']).to_owned();
    (!v.is_empty() && !v.starts_with('-')).then_some(v)
}

/// `backgrounded · e32fa35d · placed-by-server` → `e32fa35d`.
pub fn parse_backgrounded(out: &str) -> Option<String> {
    let line = out
        .lines()
        .find(|l| l.trim_start().starts_with("backgrounded"))?;
    let id = line.split('·').nth(1)?.trim();
    valid_job_id(id).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_reply_answers_before_the_server_stops_waiting() {
        let wait = crate::fleet::server::Settings::default().command_wait;
        assert!(REPLY_DEADLINE + std::time::Duration::from_secs(5) <= wait);
    }

    #[test]
    fn session_names_are_checked() {
        assert_eq!(session_name("  fix login ").unwrap(), "fix login");
        for bad in [
            "",
            "  ",
            "-x",
            "--help",
            "a\nb",
            "a\u{1b}[31m",
            &"n".repeat(201),
        ] {
            assert!(session_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn dispatch_names_are_cleaned_not_refused() {
        assert_eq!(dispatch_name("fix login"), "fix login");
        assert_eq!(dispatch_name("--help me"), "help me");
        assert_eq!(dispatch_name("a\nb\u{1b}"), "a b");
        assert_eq!(dispatch_name(""), "task");
        assert_eq!(dispatch_name("- -"), "task");
        assert_eq!(dispatch_name(&"n".repeat(300)).chars().count(), MAX_NAME);
    }

    #[test]
    fn model_names_are_checked() {
        for ok in ["opus", "sonnet", "claude-opus-4-5", "opus[1m]", "haiku-4.5"] {
            assert!(valid_model(ok), "{ok}");
        }
        for bad in ["", "-x", "--help", "a b", "x;rm", &"a".repeat(101)] {
            assert!(!valid_model(bad), "{bad}");
        }
    }

    #[test]
    fn discard_value_is_read_from_rms_refusal() {
        let said = "Error: worktree has 1 unpushed commit.\nRun again with --discard-unpushed 7f3a9c to remove it anyway.";
        assert_eq!(discard_value(said).as_deref(), Some("7f3a9c"));
        assert_eq!(
            discard_value("use `--discard-unpushed=abc.def`").as_deref(),
            Some("abc.def")
        );
        assert_eq!(discard_value("no hint here"), None);
        assert_eq!(discard_value("--discard-unpushed --all"), None);
        assert_eq!(discard_value("--discard-unpushed $(rm -rf x)"), None);
    }

    #[test]
    fn parses_job_id() {
        let out = "backgrounded · e32fa35d · placed-by-server\n  claude agents ...\n  claude attach e32fa35d ...\n";
        assert_eq!(parse_backgrounded(out).as_deref(), Some("e32fa35d"));
        assert_eq!(parse_backgrounded("oops"), None);
        assert_eq!(parse_backgrounded("backgrounded"), None);
        assert_eq!(parse_backgrounded("backgrounded · --evil · x"), None);
    }

    /// A fake `claude` that logs its argv and cwd and serves a canned `agents` listing.
    struct Fake {
        dir: tempfile::TempDir,
    }

    impl Fake {
        fn new() -> Fake {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(
                dir.path().join("agents.json"),
                r#"[{"id":"e32fa35d","sessionId":"e32fa35d-1111-2222-3333-444444444444","name":"n","cwd":"/r","kind":"background","state":"working"}]"#,
            )
            .unwrap();
            std::fs::write(
                dir.path().join("claude.sh"),
                r#"echo "$PWD|$*" >> "$FAKE_DIR/calls.log"
case "$1" in
  agents) if [ -f "$FAKE_DIR/hidden" ]; then n=$(cat "$FAKE_DIR/hidden"); if [ "$n" -gt 0 ]; then echo $((n-1)) > "$FAKE_DIR/hidden"; echo '[]'; exit 0; fi; fi; cat "$FAKE_DIR/agents.json" ;;
  --bg) printf 'backgrounded · e32fa35d · placed-by-server\n  claude agents ...\n' ;;
  stop|rm) [ -f "$FAKE_DIR/refuse" ] && { echo "kept: 1 unpushed commit"; exit 1; }; [ "$2" = "boom" ] && { echo "no such job" >&2; exit 3; }; true ;;
  respawn) while [ -f "$FAKE_DIR/hold" ]; do sleep 0.05; done
    [ -f "$FAKE_DIR/broken" ] && { echo "Error: no space left" >&2; exit 1; }
    [ -f "$FAKE_DIR/looks" ] && cwd=$(sed -n 's/.*"cwd": *"\([^"]*\)".*/\1/p' "$FAKE_DIR/cfg/jobs/$2/state.json" 2>/dev/null)
    [ -n "$cwd" ] && [ ! -d "$cwd" ] && { echo "Workspace not trusted. $cwd could not be resolved on disk." >&2; exit 1; }
    [ -n "$SLOW_RESPAWN" ] && sleep "$SLOW_RESPAWN"; echo "$2" >> "$FAKE_DIR/respawned" ;;
esac
"#,
            )
            .unwrap();
            Fake { dir }
        }

        fn cli(&self) -> ClaudeCli {
            let mut cli = ClaudeCli::new(vec![
                "sh".into(),
                self.dir.path().join("claude.sh").display().to_string(),
            ]);
            cli.env
                .insert("FAKE_DIR".into(), self.dir.path().display().to_string());
            cli.config_dir = Some(self.dir.path().join("cfg"));
            cli
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("calls.log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    #[tokio::test]
    async fn list_runs_agents_json_all() {
        let fake = Fake::new();
        let list = fake.cli().list().await.unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].degraded);
        assert!(fake.calls()[0].ends_with("|agents --json --all"));
    }

    #[tokio::test]
    async fn dispatch_runs_in_repo_dir_and_resolves_session_id() {
        let fake = Fake::new();
        let repo = tempfile::tempdir().unwrap();
        let got = fake
            .cli()
            .dispatch(repo.path(), "my-task", "-p do the thing")
            .await
            .unwrap();
        assert_eq!(
            got,
            Dispatched {
                job_id: "e32fa35d".into(),
                session_id: "e32fa35d-1111-2222-3333-444444444444".into(),
                session: None,
            }
        );
        let first = fake.calls()[0].clone();
        let (cwd, args) = first.split_once('|').unwrap();
        assert_eq!(
            PathBuf::from(cwd).canonicalize().unwrap(),
            repo.path().canonicalize().unwrap()
        );
        // `--` keeps a prompt that starts with a dash from being read as a claude flag.
        assert_eq!(
            args,
            format!("--bg --name=my-task {APPROVE_PROJECT_MCP} -- -p do the thing")
        );
    }

    /// Nobody is there to answer Claude Code's "New MCP server found in this project": a session
    /// started or resumed (a move) here is told the answer, or it never reads its prompt.
    #[tokio::test]
    async fn starts_and_resumes_approve_the_projects_mcp_servers() {
        let v = APPROVE_PROJECT_MCP.strip_prefix("--settings=").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(v).unwrap(),
            serde_json::json!({"enableAllProjectMcpServers": true})
        );
        let fake = Fake::new();
        let repo = tempfile::tempdir().unwrap();
        let sid = "e32fa35d-1111-2222-3333-444444444444";
        fake.cli()
            .resume_bg(repo.path(), sid, "n", Some("opus"), None, "go on")
            .await
            .unwrap();
        let first = fake.calls()[0].clone();
        assert_eq!(
            first.split_once('|').unwrap().1,
            format!("--bg --resume {sid} --name=n --model=opus {APPROVE_PROJECT_MCP} -- go on")
        );
    }

    #[tokio::test]
    async fn dispatch_reads_the_new_session_from_its_job_file_without_listing() {
        let fake = Fake::new();
        let repo = tempfile::tempdir().unwrap();
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        let cwd = repo.path().display().to_string();
        std::fs::write(
            job.join("state.json"),
            serde_json::json!({
                "sessionId": "e32fa35d-9999-2222-3333-444444444444",
                "name": "my-task", "state": "working", "cwd": cwd,
                "createdAt": "2026-12-11T06:17:52.372Z",
            })
            .to_string(),
        )
        .unwrap();
        // Listing would say otherwise: it must not be asked.
        std::fs::write(fake.dir.path().join("hidden"), "99").unwrap();
        let got = fake
            .cli()
            .dispatch(repo.path(), "my-task", "go")
            .await
            .unwrap();
        assert_eq!(got.session_id, "e32fa35d-9999-2222-3333-444444444444");
        let row = got.session.unwrap();
        assert_eq!(
            (row.job_id.as_str(), row.name.as_str(), row.kind.as_str()),
            ("e32fa35d", "my-task", "background")
        );
        assert_eq!((row.cwd.as_str(), row.project_dir.as_str()), (&*cwd, &*cwd));
        assert_eq!(row.state, crate::fleet::proto::SessionState::Working);
        assert_eq!(row.created_at, Some(1_796_969_872_372));
        assert!(
            !row.project.is_empty(),
            "grouped with the folder's other sessions"
        );
        assert!(!fake.calls().iter().any(|c| c.contains("|agents ")));
    }

    #[tokio::test]
    async fn dispatch_waits_for_a_job_that_is_listed_late() {
        let fake = Fake::new();
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(fake.dir.path().join("hidden"), "1").unwrap();
        let got = fake.cli().dispatch(repo.path(), "t", "p").await.unwrap();
        assert_eq!(got.session_id, "e32fa35d-1111-2222-3333-444444444444");
        let listings = fake
            .calls()
            .iter()
            .filter(|c| c.contains("|agents "))
            .count();
        assert_eq!(listings, 2);

        // A job that never shows up fails once the wait runs out.
        std::fs::write(fake.dir.path().join("hidden"), "99").unwrap();
        let err = fake
            .cli()
            .dispatch(repo.path(), "t", "p")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not in claude agents"), "{err}");
    }

    #[tokio::test]
    async fn stop_and_remove_by_job_and_session() {
        let fake = Fake::new();
        let cli = fake.cli();
        cli.stop("e32fa35d").await.unwrap();
        cli.remove("e32fa35d").await.unwrap();
        cli.stop_session("e32fa35d-1111-2222-3333-444444444444")
            .await
            .unwrap();
        let calls = fake.calls();
        assert!(calls[0].ends_with("|stop e32fa35d"));
        assert!(calls[1].ends_with("|rm e32fa35d"));
        assert!(calls.last().unwrap().ends_with("|stop e32fa35d"));
        assert!(cli.stop_session("unknown").await.is_err());
    }

    /// A fake whose only session has an id no other test marks as moving (the marker is
    /// process-wide).
    fn fake_with_session(sid: &str) -> Fake {
        let fake = Fake::new();
        std::fs::write(
            fake.dir.path().join("agents.json"),
            format!(
                r#"[{{"id":"e32fa35d","sessionId":"{sid}","name":"n","cwd":"/r","kind":"background","state":"working"}}]"#
            ),
        )
        .unwrap();
        fake
    }

    /// A fake whose only session finished at 1000.
    fn fake_done(sid: &str) -> Fake {
        let fake = fake_with_session(sid);
        let agents = fake.dir.path().join("agents.json");
        let done = std::fs::read_to_string(&agents).unwrap();
        std::fs::write(&agents, done.replace("working", "done")).unwrap();
        write_job(&fake, r#"{"updatedAt":"1970-01-01T00:00:01Z"}"#);
        fake
    }

    fn write_job(fake: &Fake, state: &str) {
        let dir = fake.cli().resolved_config_dir().join("jobs/e32fa35d");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), state).unwrap();
    }

    async fn not_finished(fake: &Fake, sid: &str) {
        let e = fake
            .cli()
            .remove_finished_session(sid, 1000)
            .await
            .unwrap_err();
        assert_eq!(e.to_string(), crate::fleet::proto::NOT_FINISHED);
        assert!(!fake.calls().iter().any(|c| c.contains("|rm ")));
    }

    #[tokio::test]
    async fn remove_finished_removes_one_as_the_server_saw_it() {
        let sid = "e32fa35d-7777-2222-3333-444444444444";
        let fake = fake_done(sid);
        let r = fake.cli().remove_finished_session(sid, 1000).await.unwrap();
        assert_eq!(r, None);
        assert!(fake.calls().last().unwrap().ends_with("|rm e32fa35d"));
    }

    #[tokio::test]
    async fn remove_finished_leaves_one_at_work_or_not_listed() {
        let sid = "e32fa35d-7778-2222-3333-444444444444";
        not_finished(&fake_with_session(sid), sid).await;
        not_finished(&fake_done(sid), "e32fa35d-8888-2222-3333-444444444444").await;
    }

    #[tokio::test]
    async fn remove_finished_leaves_one_that_finished_again() {
        let sid = "e32fa35d-7781-2222-3333-444444444444";
        let fake = fake_done(sid);
        write_job(&fake, r#"{"updatedAt":"1970-01-01T00:00:02Z"}"#);
        not_finished(&fake, sid).await;
    }

    #[tokio::test]
    async fn remove_finished_leaves_one_with_a_message_queued() {
        let sid = "e32fa35d-7782-2222-3333-444444444444";
        let fake = fake_done(sid);
        write_job(
            &fake,
            r#"{"updatedAt":"1970-01-01T00:00:01Z","queuedPrompt":"wrap up"}"#,
        );
        not_finished(&fake, sid).await;
    }

    #[tokio::test]
    async fn remove_finished_leaves_one_being_restarted() {
        let sid = "e32fa35d-7783-2222-3333-444444444444";
        let fake = fake_done(sid);
        let _restart = super::super::lock::restarting(sid);
        not_finished(&fake, sid).await;
    }

    #[tokio::test]
    async fn remove_finished_leaves_one_woken_for_a_message() {
        let sid = "e32fa35d-7793-2222-3333-444444444444";
        let fake = fake_done(sid);
        // Up, its message not written yet; then written, its turn not showing yet.
        let woken = Woken::new("e32fa35d", sid);
        not_finished(&fake, sid).await;
        drop(woken);
        assert!(!super::super::lock::is_restarting(sid));
        not_finished(&fake, sid).await;
    }

    #[tokio::test]
    async fn remove_finished_leaves_one_whose_move_began_while_it_waited() {
        let sid = "e32fa35d-7779-2222-3333-444444444444";
        let fake = fake_done(sid);
        let cli = fake.cli();
        let turn = super::super::lock::wait(sid).await.unwrap();
        let task = tokio::spawn(async move { cli.remove_finished_session(sid, 1000).await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        super::super::lock::set_moving(sid, "mini-1");
        drop(turn);
        let r = task.await.unwrap();
        super::super::lock::clear_moving(sid);
        assert!(r.unwrap_err().to_string().contains("being moved"));
        assert!(!fake.calls().iter().any(|c| c.contains("|rm ")));
    }

    #[tokio::test]
    async fn remove_finished_tells_a_refusal_from_a_failure() {
        let sid = "e32fa35d-7780-2222-3333-444444444444";
        let fake = fake_done(sid);
        std::fs::write(fake.dir.path().join("refuse"), "").unwrap();
        let r = fake.cli().remove_finished_session(sid, 1000).await.unwrap();
        assert_eq!(r.as_deref(), Some("kept: 1 unpushed commit"));
        std::fs::remove_file(fake.dir.path().join("agents.json")).unwrap();
        assert!(fake.cli().remove_finished_session(sid, 1000).await.is_err());
    }

    #[tokio::test]
    async fn stop_refused_while_marked_moving() {
        let sid = "e32fa35d-5555-2222-3333-444444444444";
        let fake = fake_with_session(sid);
        let cli = fake.cli();
        super::super::lock::set_moving(sid, "mini-1");
        for res in [cli.stop_session(sid).await, cli.remove_session(sid).await] {
            assert_eq!(
                res.unwrap_err().to_string(),
                "the session is being moved to mini-1"
            );
        }
        let calls = fake.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.contains("|stop ") || c.contains("|rm ")),
            "{calls:?}"
        );
        super::super::lock::clear_moving(sid);
        cli.stop_session(sid).await.unwrap();
        assert!(fake.calls().last().unwrap().ends_with("|stop e32fa35d"));
    }

    #[tokio::test]
    async fn reply_allowed_while_marked_moving() {
        let sid = "e32fa35d-6666-2222-3333-444444444444";
        let fake = fake_with_session(sid);
        let cli = fake.cli();
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("state.json"), r#"{"name":"n","state":"done"}"#).unwrap();
        super::super::lock::set_moving(sid, "mini-1");
        let res = cli.reply_session(sid, "wind down").await;
        super::super::lock::clear_moving(sid);
        res.unwrap();
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(job.join("state.json")).unwrap())
                .unwrap();
        assert_eq!(state["queuedPrompt"], "wind down");
    }

    #[tokio::test]
    async fn pin_session_edits_pins_json_in_the_config_dir() {
        let fake = Fake::new();
        let cli = fake.cli();
        let sid = "e32fa35d-1111-2222-3333-444444444444";
        cli.pin_session(sid, true).await.unwrap();
        let pins = fake.dir.path().join("cfg/jobs/pins.json");
        let ids: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(&pins).unwrap()).unwrap();
        assert_eq!(ids, ["e32fa35d"]);
        cli.pin_session(sid, false).await.unwrap();
        let ids: Vec<String> =
            serde_json::from_str(&std::fs::read_to_string(&pins).unwrap()).unwrap();
        assert!(ids.is_empty());
        assert!(cli.pin_session("unknown", true).await.is_err());
    }

    #[tokio::test]
    async fn rename_order_and_reply_edit_the_job_files() {
        let fake = Fake::new();
        let cli = fake.cli();
        let sid = "e32fa35d-1111-2222-3333-444444444444";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("state.json"), r#"{"name":"n","state":"done"}"#).unwrap();
        let state = || -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(job.join("state.json")).unwrap()).unwrap()
        };

        cli.rename_session(sid, "  better name ").await.unwrap();
        assert_eq!(state()["name"], "better name");
        assert_eq!(state()["nameSource"], "user");
        assert_eq!(state()["state"], "done");
        for bad in ["", "   ", "two\nlines"] {
            assert!(cli.rename_session(sid, bad).await.is_err(), "{bad:?}");
        }
        assert!(cli.rename_session("unknown", "x").await.is_err());

        cli.set_session_order(sid, 1_796_109_999_999).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(job.join("stateOrder")).unwrap(),
            "1796109999999"
        );
        assert_eq!(cli.list().await.unwrap()[0].order, Some(1_796_109_999_999));

        // No background service is listening for this config dir, so the reply is queued as the
        // next prompt and the session restarted to deliver it.
        cli.reply_session(sid, "carry on").await.unwrap();
        assert_eq!(state()["queuedPrompt"], "carry on");
        // On a loaded machine the restart can outlast `RESTART_WAIT`, so the reply answers
        // first and the restart is recorded a moment later.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !fake
            .calls()
            .last()
            .is_some_and(|c| c.ends_with("|respawn e32fa35d"))
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(fake.calls().last().unwrap().ends_with("|respawn e32fa35d"));
        assert!(cli.reply_session(sid, " \n").await.is_err());

        // A restart slower than the reply waits keeps going after the reply has answered.
        let mut slow = cli.clone();
        slow.env.insert("SLOW_RESPAWN".into(), "1".into());
        let respawned = fake.dir.path().join("respawned");
        let _ = std::fs::remove_file(&respawned);
        let t0 = std::time::Instant::now();
        slow.reply_session(sid, "and more").await.unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_millis(900));
        assert!(!respawned.exists(), "answered before the restart finished");
        let deadline = t0 + std::time::Duration::from_secs(5);
        while !respawned.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(respawned.exists(), "the restart was cut short");
    }

    /// However a session ended, a reply is its next prompt and starts it again.
    #[tokio::test]
    async fn a_reply_wakes_a_session_however_it_ended() {
        let fake = Fake::new();
        let cli = fake.cli();
        // Its own id: restarts are marked for the whole process.
        let sid = "e32fa35d-5151-2222-3333-444444444444";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        for state in ["done", "failed", "stopped", "blocked", "working"] {
            let was = fake.calls().len();
            let json = format!(r#"{{"sessionId":"{sid}","state":"{state}"}}"#);
            std::fs::write(job.join("state.json"), json).unwrap();
            cli.reply_session(sid, "carry on").await.unwrap();
            let now = std::fs::read_to_string(job.join("state.json")).unwrap();
            let now: serde_json::Value = serde_json::from_str(&now).unwrap();
            assert_eq!(now["queuedPrompt"], "carry on", "{state}");
            // On a loaded machine the reply can answer before the restart is recorded.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let woken =
                || (fake.calls().iter().skip(was)).any(|c| c.ends_with("|respawn e32fa35d"));
            while !woken() && std::time::Instant::now() < deadline {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(woken(), "{state}");
        }
    }

    /// The job's file of a session asleep in `cwd`, under an id of its own (restarts are marked for the
    /// whole process): the id, and the file.
    fn asleep_in(fake: &Fake, n: u32, cwd: &Path) -> (String, PathBuf) {
        let sid = format!("e32fa35d-{n}-2222-3333-444444444444");
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        let transcript = fake.dir.path().join("t.jsonl");
        std::fs::write(&transcript, dialogs(&["t1"], 0)).unwrap();
        let state = serde_json::json!({"sessionId": sid, "state": "done", "cwd": cwd, "originCwd": cwd,
            "linkScanPath": transcript});
        std::fs::write(job.join("state.json"), state.to_string()).unwrap();
        // As Claude Code does: it starts one only in a folder that is there.
        std::fs::write(fake.dir.path().join("looks"), "").unwrap();
        (sid, job.join("state.json"))
    }

    fn json(file: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
    }

    /// Waits until `respawned` has a line per start, `n` of them.
    async fn started(fake: &Fake, n: usize) {
        let file = fake.dir.path().join("respawned");
        let all = || std::fs::read_to_string(&file).unwrap_or_default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while all().lines().count() < n && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(all().lines().count(), n, "{:?}", fake.calls());
    }

    /// Claude Code doesn't start a session whose folder is gone. One whose worktree was removed goes on
    /// in its project's folder, whatever wakes it.
    #[tokio::test]
    async fn whatever_wakes_a_session_whose_worktree_is_gone_starts_it_in_its_project() {
        #[derive(Debug)]
        enum By {
            Reply,
            Answer,
            Message,
            Notice,
            TwoReplies,
            ReplyAndMessage,
            ReplyAfterAnOldOne,
            Respawn,
        }
        let all = [
            By::Reply,
            By::Answer,
            By::Message,
            By::Notice,
            By::TwoReplies,
            By::ReplyAndMessage,
            By::ReplyAfterAnOldOne,
            By::Respawn,
        ];
        for (n, by) in (7801..).zip(all) {
            let fake = Fake::new();
            let cli = fake.cli();
            let app = fake.dir.path().join("app");
            std::fs::create_dir_all(&app).unwrap();
            let (sid, file) = asleep_in(&fake, n, &app.join(".claude/worktrees/gone"));
            let woken = |w: Result<Option<Woken>>| w.unwrap().unwrap();
            let mut starts = 1;
            let queued = match by {
                By::Reply => {
                    cli.reply_session(&sid, "go on").await.unwrap();
                    vec!["go on"]
                }
                By::Answer => {
                    let got = cli.reply_to_dialog(&sid, "Yes.", Some("t1")).await;
                    got.unwrap();
                    vec!["Yes."]
                }
                By::Message => {
                    let mut w = woken(cli.wake_session(&sid).await);
                    w.restart.take().unwrap().await.unwrap().unwrap();
                    vec![]
                }
                By::Notice => {
                    let mut w = woken(cli.wake_unless_stopped(&sid).await);
                    w.restart.take().unwrap().await.unwrap().unwrap();
                    vec![]
                }
                By::TwoReplies => {
                    let (a, b) =
                        tokio::join!(cli.reply_session(&sid, "a"), cli.reply_session(&sid, "b"));
                    a.unwrap();
                    b.unwrap();
                    // The fake has no service to take the second one.
                    starts = 2;
                    vec!["a", "b"]
                }
                By::ReplyAndMessage => {
                    let hold = fake.dir.path().join("hold");
                    std::fs::write(&hold, "").unwrap();
                    cli.reply_session(&sid, "go on").await.unwrap();
                    let w = woken(cli.wake_session(&sid).await);
                    assert!(w.restart.is_none(), "the reply starts it");
                    std::fs::remove_file(&hold).unwrap();
                    vec!["go on"]
                }
                By::ReplyAfterAnOldOne => {
                    super::super::jobfiles::queue_prompt(
                        &fake.dir.path().join("cfg"),
                        "e32fa35d",
                        "from before",
                    )
                    .unwrap();
                    cli.reply_session(&sid, "go on").await.unwrap();
                    vec!["from before", "go on"]
                }
                // A model change, a rewind, a move that was called off.
                By::Respawn => {
                    cli.respawn("e32fa35d").await.unwrap();
                    vec![]
                }
            };
            started(&fake, starts).await;
            let now = json(&file);
            assert_eq!(now["cwd"], serde_json::json!(app), "{by:?}");
            assert_eq!(now["originCwd"], serde_json::json!(app), "{by:?}");
            let mut got: Vec<_> = now["queuedPrompt"].as_str().unwrap_or("").lines().collect();
            if matches!(by, By::TwoReplies) {
                // Whichever came first.
                got.sort_unstable();
            }
            assert_eq!(got, queued, "{by:?}");
            assert_eq!(now["sessionId"], serde_json::json!(sid), "{by:?}");
        }
    }

    /// With its project gone too, nothing can start it: that is said, in words, and nothing is kept
    /// that would count as sent.
    #[tokio::test]
    async fn a_session_with_no_folder_left_says_so_and_keeps_no_reply() {
        let fake = Fake::new();
        let cli = fake.cli();
        let lost = fake.dir.path().join("lost/.claude/worktrees/gone");
        let (sid, file) = asleep_in(&fake, 7811, &lost);
        let before = json(&file);
        let want = format!(
            "its folder is gone. Make it again on the session's machine, then try again: mkdir -p '{}'",
            lost.display()
        );
        let said = cli.reply_session(&sid, "go on").await.unwrap_err();
        assert_eq!(said.to_string(), want);
        let said = cli.reply_to_dialog(&sid, "Yes.", Some("t1")).await;
        assert_eq!(said.unwrap_err().to_string(), want);
        let mut woken = cli.wake_session(&sid).await.unwrap().unwrap();
        let said = woken.restart.take().unwrap().await.unwrap().unwrap_err();
        assert_eq!(said.to_string(), want);
        assert_eq!(json(&file), before, "nothing of it is kept");
        assert!(!fake.calls().iter().any(|c| c.contains("|respawn ")));
        // Made again, as it says: it goes.
        std::fs::create_dir_all(&lost).unwrap();
        // The message that could not wake it is kept still, and waits for who has the session's lock:
        // the reply doesn't wait for that one in turn.
        let t0 = std::time::Instant::now();
        cli.reply_session(&sid, "go on").await.unwrap();
        assert!(t0.elapsed() < std::time::Duration::from_secs(10));
        drop(woken);
        started(&fake, 1).await;
        assert_eq!(json(&file)["cwd"], before["cwd"]);
    }

    /// Why Claude Code doesn't start one is for the log: the user reads what became of the reply.
    #[tokio::test]
    async fn a_reply_that_waits_for_a_session_says_so_in_words() {
        let fake = Fake::new();
        let (sid, file) = asleep_in(&fake, 7812, fake.dir.path());
        std::fs::write(fake.dir.path().join("broken"), "").unwrap();
        // However long the fake takes to fail on a busy machine.
        let cli = fake.cli();
        let said = loop {
            if let Err(e) = cli.reply_session(&sid, "go on").await {
                break e.to_string();
            }
        };
        assert_eq!(
            said,
            "the reply is queued: the session could not be started. Open it in pooltime view to see \
             why; it gets the reply when it starts"
        );
        assert_eq!(json(&file)["queuedPrompt"], "go on", "once");
    }

    /// A session file with a dialog open per id, the last without a result.
    fn dialogs(ids: &[&str], done: usize) -> String {
        let row = |v: serde_json::Value| format!("{v}\n");
        let ask = |id: &&str| {
            row(
                serde_json::json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "AskUserQuestion",
                 "input": {"questions": [{"question": "Continue?", "options": []}]}}]}}),
            )
        };
        let end = |id: &&str| {
            row(serde_json::json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": "The user answered"}]}}))
        };
        let ended = ids[..done].iter().flat_map(|id| [ask(id), end(id)]);
        ended.chain(ids[done..].iter().map(ask)).collect()
    }

    /// Words for one dialog never reach another, nor a session that has to be started for them.
    #[tokio::test]
    async fn a_reply_for_a_dialog_goes_only_there() {
        use crate::fleet::proto::MOVED_ON;
        let fake = Fake::new();
        let cli = fake.cli();
        let sid = "e32fa35d-1111-2222-3333-444444444444";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        let transcript = fake.dir.path().join("t.jsonl");
        let write = |text: String, needs: &str| {
            std::fs::write(&transcript, text).unwrap();
            let state = serde_json::json!({"sessionId": sid, "linkScanPath": transcript,
                "state": if needs.is_empty() { "working" } else { "blocked" }, "needs": needs});
            std::fs::write(job.join("state.json"), state.to_string()).unwrap();
        };
        let queued = || {
            let text = std::fs::read_to_string(job.join("state.json")).unwrap();
            text.contains("queuedPrompt")
        };
        let running = serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "b", "name": "Bash", "input": {"command": "ls"}}]}})
        .to_string();
        for (text, needs, dialog, goes) in [
            (
                dialogs(&["t1", "t2"], 1),
                "answer: Continue?",
                Some("t1"),
                false,
            ),
            (
                dialogs(&["t1", "t2"], 1),
                "answer: Continue?",
                Some("t2"),
                true,
            ),
            // For a question in its text, with a dialog open since, here or in the transcript soon.
            (dialogs(&["t1"], 0), "", Some(""), false),
            (dialogs(&["t1"], 1), "answer: Drop it?", Some(""), false),
            (dialogs(&["t1"], 1), "", Some(""), true),
            // The dialog was answered and none is open.
            (dialogs(&["t1"], 1), "", Some("t1"), false),
            // A permission prompt takes any words too.
            (
                dialogs(&["t1"], 1),
                "approve Bash: rm -rf build",
                Some(""),
                false,
            ),
            (dialogs(&["t1"], 1) + &running, "Bash", Some(""), false),
            (dialogs(&["t1"], 1) + &running, "", None, true),
            // Forced, or from an older server.
            (dialogs(&["t1"], 0), "", None, true),
        ] {
            write(text, needs);
            let got = cli.reply_to_dialog(sid, "Yes.", dialog).await;
            assert_eq!(got.is_ok(), goes, "{dialog:?} {needs}: {got:?}");
            if let Err(e) = got {
                assert_eq!(e.to_string(), MOVED_ON);
            }
            assert_eq!(queued(), goes, "{dialog:?} {needs}");
        }
        // No transcript to go by: in doubt, no.
        write(String::new(), "");
        std::fs::remove_file(&transcript).unwrap();
        assert!(cli.reply_to_dialog(sid, "Yes.", Some("t1")).await.is_err());
        assert!(!queued());
    }

    #[tokio::test]
    async fn waking_a_session_starts_it_once_and_queues_nothing() {
        let fake = Fake::new();
        // Its own id: restarts are marked for the whole process.
        let sid = "e32fa35d-7792-2222-3333-444444444444";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        let state = format!(r#"{{"sessionId":"{sid}","resumeSessionId":"later-id"}}"#);
        std::fs::write(job.join("state.json"), &state).unwrap();
        let respawns = |fake: &Fake| {
            let calls = fake.calls();
            calls.iter().filter(|c| c.contains("|respawn ")).count()
        };
        let mut slow = fake.cli();
        slow.env.insert("SLOW_RESPAWN".into(), "1".into());
        // By any id it goes by; a second message while it starts doesn't start it again.
        let mut first = slow.wake_session("later-id").await.unwrap().unwrap();
        assert_eq!(first.job_id, "e32fa35d");
        let second = slow.wake_session(sid).await.unwrap().unwrap();
        assert_eq!(second.job_id, "e32fa35d");
        assert!(second.restart.is_none() && second.starting(), "the first's");
        first.restart.take().unwrap().await.unwrap().unwrap();
        let after = std::fs::read_to_string(job.join("state.json")).unwrap();
        assert!(!after.contains("queuedPrompt"), "{after}");

        // One that runs is left alone.
        assert!(super::super::lock::is_restarting(sid), "until delivered");
        drop((first, second));
        assert!(!super::super::lock::is_restarting(sid));
        assert_eq!(respawns(&fake), 1);
        let listed = format!(
            r#"[{{"id":"e32fa35d","sessionId":"{sid}","pid":{},"kind":"background"}}]"#,
            std::process::id()
        );
        std::fs::write(fake.dir.path().join("agents.json"), listed).unwrap();
        let up = fake.cli().wake_session(sid).await.unwrap().unwrap();
        assert!(!up.starting());
        drop(up);
        // One a respawn or a rewind holds is on its way back: not an error.
        let turn = super::super::lock::wait(sid).await.unwrap();
        let held = fake.cli().wake_session(sid).await.unwrap().unwrap();
        assert!(held.starting());
        drop(turn);
        assert!(!held.starting());
        assert_eq!(respawns(&fake), 1);
    }

    /// A killed one is `failed` and one that was put to sleep stays as it was; `stopped` is only what
    /// somebody stopped.
    #[tokio::test]
    async fn pooltimes_own_words_start_any_session_but_a_stopped_one() {
        let fake = Fake::new();
        let sid = "e32fa35d-7794-2222-3333-444444444444";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        for state in ["stopped", "failed", "done", "working", "blocked"] {
            let json = format!(r#"{{"sessionId":"{sid}","state":"{state}"}}"#);
            std::fs::write(job.join("state.json"), json).unwrap();
            let was = fake.calls().len();
            let got = fake.cli().wake_unless_stopped(sid).await;
            assert_eq!(got.is_err(), state == "stopped", "{state}");
            if let Ok(woken) = got {
                let restart = woken.unwrap().restart.take();
                restart.unwrap().await.unwrap().unwrap();
            }
            let new = fake.calls().split_off(was);
            let started = new.iter().any(|c| c.contains("|respawn "));
            assert_eq!(started, state != "stopped", "{state}");
        }
    }

    #[tokio::test]
    async fn a_session_a_move_stopped_or_that_is_not_here_is_not_woken() {
        let fake = Fake::new();
        let sid = "e32fa35d-7791-2222-3333-444444444444";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        let state = format!(r#"{{"sessionId":"{sid}"}}"#);
        std::fs::write(job.join("state.json"), state).unwrap();
        assert!(fake
            .cli()
            .wake_session("elsewhere")
            .await
            .unwrap()
            .is_none());
        super::super::lock::set_moving(sid, "mini-1");
        super::super::lock::set_move_stopped(sid);
        let got = fake.cli().wake_session(sid).await.unwrap();
        super::super::lock::clear_moving(sid);
        assert!(got.is_none());
        assert!(!fake.calls().iter().any(|c| c.contains("|respawn ")));
    }

    /// Claude Code clears what is queued for a session as it starts it: a reply queued just then would be
    /// lost, and counted as sent.
    #[tokio::test]
    async fn a_reply_to_a_session_that_is_being_started_waits_for_it_and_is_not_queued() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let fake = Fake::new();
        let root = fake.dir.path().to_owned();
        let (sid, file) = asleep_in(&fake, 7821, &root);
        std::fs::write(root.join("hold"), "").unwrap();
        let mut cli = fake.cli();
        cli.control_socket = Some(root.join("s"));
        let listener = tokio::net::UnixListener::bind(root.join("s")).unwrap();
        let (tried, mut tries) = tokio::sync::mpsc::unbounded_channel();
        let up = root.join("respawned");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let mut read = tokio::io::BufReader::new(read);
                read.read_line(&mut line).await.unwrap();
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let there = up.exists();
                let answer = match req["op"].as_str() {
                    Some("has") => serde_json::json!({"ok": true, "op": "has", "present": there}),
                    Some("reply") if there => serde_json::json!({"ok": true}),
                    _ => serde_json::json!({"ok": false, "code": "ENOJOB", "error": "no such job"}),
                };
                write
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
                if req["op"] == "reply" {
                    let _ = tried.send((req["text"].clone(), there));
                }
            }
        });
        // Another session's message starts it, and isn't written to it before the reply comes.
        let woken = cli.wake_session(&sid).await.unwrap().unwrap();
        assert!(woken.restart.is_some());
        let (c, s) = (cli.clone(), sid.clone());
        let reply = tokio::spawn(async move { c.reply_session(&s, "go on").await });
        assert_eq!(tries.recv().await.unwrap(), ("go on".into(), false));
        std::fs::remove_file(root.join("hold")).unwrap();
        reply.await.unwrap().unwrap();
        let mut taken = 0;
        while let Ok((_, there)) = tries.try_recv() {
            taken += usize::from(there);
        }
        assert_eq!(taken, 1, "once");
        assert_eq!(json(&file)["queuedPrompt"], serde_json::Value::Null);
        let calls = fake.calls();
        let starts = calls.iter().filter(|c| c.contains("|respawn ")).count();
        assert_eq!(starts, 1, "{calls:?}");
    }

    /// A background service that runs the session once `up` is there: the words it was given.
    fn service(at: &Path, up: PathBuf) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::UnixListener::bind(at).unwrap();
        let (given, all) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let mut read = tokio::io::BufReader::new(read);
                read.read_line(&mut line).await.unwrap();
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let there = up.exists();
                let answer = match req["op"].as_str() {
                    Some("has") => {
                        serde_json::json!({"ok": true, "present": there, "alive": there})
                    }
                    Some("reply") if there => {
                        let _ = given.send(req["text"].as_str().unwrap().to_owned());
                        serde_json::json!({"ok": true})
                    }
                    _ => serde_json::json!({"ok": false, "code": "ENOJOB"}),
                };
                let line = format!("{answer}\n");
                write.write_all(line.as_bytes()).await.unwrap();
            }
        });
        all
    }

    /// The session has a process, with that `status`: with `shell` a command it left runs on.
    fn rests_as(root: &Path, status: &str) {
        let at = root.join("cfg/sessions");
        std::fs::create_dir_all(&at).unwrap();
        let says = serde_json::json!({"jobId": "e32fa35d", "sessionId": "t", "status": status});
        let file = at.join(format!("{}.json", std::process::id()));
        std::fs::write(file, says.to_string()).unwrap();
    }

    /// The process that a reply started ends before it has read it, and Claude Code starts another
    /// without it (docs/spikes.md, 23 of the fleet's): that one gets the reply, once (#880).
    #[tokio::test]
    async fn a_reply_whose_process_crashed_before_it_read_it_goes_again_once() {
        let fake = Fake::new();
        let root = fake.dir.path().to_owned();
        let (sid, file) = asleep_in(&fake, 7831, &root);
        std::fs::write(root.join("t.jsonl"), "").unwrap();
        let mut cli = fake.cli();
        cli.control_socket = Some(root.join("s"));
        let mut given = service(&root.join("s"), root.join("up"));
        cli.reply_session(&sid, "go on").await.unwrap();
        started(&fake, 1).await;
        assert_eq!(json(&file)["queuedPrompt"], "go on");
        // As Claude Code does: what is queued is cleared as the session starts, and its process crashes.
        let says = |state: &str| {
            let mut v = json(&file);
            v.as_object_mut().unwrap().remove("queuedPrompt");
            v["state"] = state.into();
            crate::fsutil::atomic_write(&file, v.to_string().as_bytes(), 0o600).unwrap();
        };
        says("crashed");
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(given.try_recv().is_err(), "there is no process to take it");
        rests_as(&root, "shell");
        rests_as(&root, "busy");
        says("running");
        std::fs::write(root.join("up"), "").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(given.try_recv().is_err(), "not into a turn");
        // Another session's message is nothing newer.
        drop(cli.wake_session(&sid).await.unwrap());
        rests_as(&root, "shell");
        let wait = std::time::Duration::from_secs(20);
        let got = tokio::time::timeout(wait, given.recv()).await;
        assert_eq!(got.expect("the reply was lost").unwrap(), "go on");
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(given.try_recv().is_err(), "once");
        let starts = fake
            .calls()
            .iter()
            .filter(|c| c.contains("|respawn "))
            .count();
        assert_eq!(starts, 1, "it starts nothing itself");
    }

    /// What its user said after it may take it back: the lost one never comes after that.
    #[tokio::test]
    async fn a_lost_reply_is_not_sent_after_a_newer_one() {
        let fake = Fake::new();
        let root = fake.dir.path().to_owned();
        let (sid, file) = asleep_in(&fake, 7833, &root);
        std::fs::write(root.join("t.jsonl"), "").unwrap();
        let mut cli = fake.cli();
        cli.control_socket = Some(root.join("s"));
        let mut given = service(&root.join("s"), root.join("up"));
        cli.reply_session(&sid, "delete it").await.unwrap();
        started(&fake, 1).await;
        let mut v = json(&file);
        v.as_object_mut().unwrap().remove("queuedPrompt");
        v["state"] = "crashed".into();
        crate::fsutil::atomic_write(&file, v.to_string().as_bytes(), 0o600).unwrap();
        // It is known to be lost by now, and waits for a process to sit idle.
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        std::fs::write(root.join("up"), "").unwrap();
        cli.reply_session(&sid, "no, keep it").await.unwrap();
        v["state"] = "running".into();
        crate::fsutil::atomic_write(&file, v.to_string().as_bytes(), 0o600).unwrap();
        rests_as(&root, "shell");
        assert_eq!(given.recv().await.unwrap(), "no, keep it");
        tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
        assert!(given.try_recv().is_err(), "the older one came after it");
    }

    #[tokio::test]
    async fn a_second_reply_during_a_slow_restart_waits_for_its_end() {
        let fake = Fake::new();
        // Its own id: restarts are marked for the whole process.
        let (sid, file) = asleep_in(&fake, 7822, fake.dir.path());
        let hold = fake.dir.path().join("hold");
        std::fs::write(&hold, "").unwrap();
        let cli = fake.cli();
        let key = cli.canonical_id(&sid).await;
        cli.reply_session(&sid, "first").await.unwrap();
        // Its restart goes on in the background, marked; the session's lock is free.
        assert!(super::super::lock::is_restarting(&key));
        let queued = || std::fs::read_to_string(&file).unwrap();
        // Out of time before it has started: not sent, which whoever sent it hears, and not queued.
        let short = RESTART_WAIT + std::time::Duration::from_secs(1);
        let got = cli.reply_session_within(&sid, "early", None, false, short);
        let e = got.await.unwrap_err().to_string();
        // The second one on a busy machine. The server knows both as passing.
        let passing = ["try again when", "no time left to send"];
        assert!(passing.iter().any(|w| e.contains(w)), "{e}");
        assert!(!queued().contains("early"), "{}", queued());

        let c = cli.clone();
        let second = tokio::spawn(async move { c.reply_session(&sid, "second").await });
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        assert!(!second.is_finished() && !queued().contains("second"));
        std::fs::remove_file(&hold).unwrap();
        second.await.unwrap().unwrap();
        // The session isn't up after all (no service here): it is queued for a start of its own.
        assert!(queued().contains(r"first\nsecond"), "{}", queued());
        // The marker goes when the restarts end.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while super::super::lock::is_restarting(&key) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!super::super::lock::is_restarting(&key));
    }

    /// A job resumed onto a new transcript: `claude agents` lists it under that transcript's id
    /// while it runs and under its first id while it doesn't. It keeps its first id everywhere,
    /// and the other one still works for every command.
    #[tokio::test]
    async fn a_resumed_job_keeps_its_first_id_and_answers_to_both() {
        let fake = Fake::new();
        let cli = fake.cli();
        let first = "e32fa35d-1111-2222-3333-444444444444";
        let now = "d3853600-5555-6666-7777-888888888888";
        let job = fake.dir.path().join("cfg/jobs/e32fa35d");
        std::fs::create_dir_all(&job).unwrap();
        let project = fake.dir.path().join("cfg/projects/-r");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{first}.jsonl")), "{}\n").unwrap();
        let current = project.join(format!("{now}.jsonl"));
        std::fs::write(&current, "{}\n").unwrap();
        let state = serde_json::json!({
            "sessionId": first, "resumeSessionId": now, "name": "n", "state": "done",
            "linkScanPath": current,
        });
        std::fs::write(job.join("state.json"), state.to_string()).unwrap();
        let listed = |sid: &str, running: bool| {
            let pid = if running { r#""pid":4242,"# } else { "" };
            std::fs::write(
                fake.dir.path().join("agents.json"),
                format!(
                    r#"[{{{pid}"id":"e32fa35d","sessionId":"{sid}","name":"n","cwd":"/r","kind":"background","state":"working"}}]"#
                ),
            )
            .unwrap();
        };

        // Listed under either id, it is reported under its first one.
        for (sid, running) in [(now, true), (first, false)] {
            listed(sid, running);
            let rows = cli.list().await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].session_id, first, "listed as {sid}");
            let without = cli.list_without_prs().await.unwrap();
            assert_eq!(without[0].session_id, first);
            for asked in [first, now] {
                assert_eq!(cli.job_id_for_session(asked).await.unwrap(), "e32fa35d");
                let (row, is_running) = cli.session_row(asked).await.unwrap();
                assert_eq!((row.session_id.as_str(), is_running), (first, running));
            }
        }
        // The job file names the session as well, from either id, without a listing.
        let cfg = fake.dir.path().join("cfg");
        for asked in [first, now] {
            assert_eq!(
                super::super::peek::canonical_session(&cfg, asked).as_deref(),
                Some(first)
            );
            assert_eq!(
                super::super::peek::job_for_session(&cfg, asked).as_deref(),
                Some("e32fa35d")
            );
            // The transcript read is the one the job runs now.
            assert_eq!(cli.transcript_file(asked, None).await.unwrap(), current);
        }
        assert_eq!(super::super::peek::canonical_session(&cfg, "other"), None);
        // Without `linkScanPath`, the transcript is still the current one.
        let mut bare = state.clone();
        bare.as_object_mut().unwrap().remove("linkScanPath");
        std::fs::write(job.join("state.json"), bare.to_string()).unwrap();
        assert_eq!(cli.transcript_file(first, None).await.unwrap(), current);

        // A reply by the other id reaches the job.
        cli.reply_session(now, "carry on").await.unwrap();
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(job.join("state.json")).unwrap())
                .unwrap();
        assert_eq!(state["queuedPrompt"], "carry on");
        assert_eq!(
            state["sessionId"], first,
            "the job file keeps its own fields"
        );
    }

    #[tokio::test]
    async fn failures_and_bad_ids_surface_as_errors() {
        let fake = Fake::new();
        let cli = fake.cli();
        let err = cli.stop("boom").await.unwrap_err().to_string();
        assert!(err.contains("no such job"), "{err}");
        assert!(cli.stop("--all").await.is_err());
        assert!(cli.remove("").await.is_err());
        assert!(ClaudeCli::new(vec![]).list().await.is_err());
    }
}
