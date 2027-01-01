//! What the server tells sessions of its own accord, as pooltime and never as the owner: a
//! project's assistant hears of the worktrees nobody works in any more
//! ([`crate::fleet::proto::WorktreeInfo::abandoned`]), and a session that did nothing for 3 days
//! is asked to save its work and remove itself. One whose process ended with a question dialog open is
//! told to ask again: nobody can answer that one any more. One whose user wrote to it since it asked them for
//! something is told that this still shows ([`flags`]). What was told is kept, so that a restart
//! of the server doesn't say it again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};

use super::{covers, FleetState};
use crate::fleet::agent::worktrees::LOST;
use crate::fleet::peers::line;
use crate::fleet::proto::{
    capability, ActivityKind, Command, FleetSession, SessionInfo, SessionState, SessionStatus,
    Snapshot, WorktreeInfo,
};

mod flags;

const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// A project's assistant hears of its worktrees at most this often.
const DAY: Duration = Duration::from_secs(24 * 3600);
/// How long what was told is kept once its worktree is gone.
const KEEP: Duration = Duration::from_secs(90 * 24 * 3600);
/// How long a session did nothing before it is asked to go.
const IDLE: Duration = Duration::from_secs(3 * 24 * 3600);
/// How long the session's machine may take: other messages may go first, or it has to wake it.
pub(super) const WAIT: Duration = Duration::from_secs(90);
/// Worktrees named in one notice.
const MAX_NAMED: usize = 10;
/// Characters of a path, branch or other name in a notice.
const MAX_CHARS: usize = 300;
/// What the sender of pooltime's own notices goes by (the agents know it).
const FROM: &str = "pooltime-notices";

/// What was told, in `fleet.db`.
#[derive(Clone)]
struct Told {
    conn: Arc<Mutex<Connection>>,
}

impl Told {
    /// Without a file it is kept in memory only.
    fn open(db: Option<&Path>, now_ms: u64) -> anyhow::Result<Told> {
        let conn = match db {
            Some(db) => {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .mode(0o600)
                    .open(db)
                    .with_context(|| format!("create {}", db.display()))?;
                Connection::open(db).with_context(|| format!("open {}", db.display()))?
            }
            None => Connection::open_in_memory()?,
        };
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS notices_told (
                 about TEXT PRIMARY KEY,
                 version TEXT NOT NULL,
                 at INTEGER NOT NULL
             );",
        )?;
        let cutoff = now_ms.saturating_sub(KEEP.as_millis() as u64);
        conn.execute("DELETE FROM notices_told WHERE at < ?1", [cutoff as i64])?;
        Ok(Told {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What was told `about` something, and when.
    fn get(&self, about: &str) -> anyhow::Result<Option<(String, u64)>> {
        let row = self
            .conn()
            .query_row(
                "SELECT version, at FROM notices_told WHERE about = ?1",
                [about],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
            )
            .optional()?;
        Ok(row)
    }

    fn put(&self, all: &[(String, String)], now_ms: u64) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for (about, version) in all {
            tx.execute(
                "INSERT OR REPLACE INTO notices_told (about, version, at) VALUES (?1, ?2, ?3)",
                params![about, version, now_ms as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// It wasn't told after all.
    fn forget(&self, all: &[(String, String)]) -> anyhow::Result<()> {
        let conn = self.conn();
        for (about, _) in all {
            conn.execute("DELETE FROM notices_told WHERE about = ?1", [about])?;
        }
        Ok(())
    }
}

/// An abandoned worktree on a machine.
#[derive(Clone, Debug, PartialEq)]
struct Left {
    machine: String,
    wt: WorktreeInfo,
}

impl Left {
    fn about(&self) -> String {
        format!("worktree:{}:{}", self.machine, self.wt.path)
    }

    /// Another one once somebody changed something in it.
    fn version(&self) -> String {
        format!("{:?}", self.wt.changed_at)
    }

    fn line(&self, now_ms: u64) -> String {
        let ago = self
            .wt
            .changed_at
            .map(|t| Duration::from_millis(now_ms.saturating_sub(t)))
            .map_or("?".into(), crate::util::human_duration);
        format!(
            "- `{}` on {} ({}): {}; last changed {ago} ago",
            plain(&self.wt.path),
            plain(&self.machine),
            plain(self.wt.branch.as_deref().unwrap_or("no branch")),
            plain(&self.wt.abandoned.join(", ")),
        )
    }
}

/// `owner/repo` of a session's project; `None` outside a GitHub checkout.
fn repo_of(project: &str) -> Option<String> {
    if project.starts_with(['~', '/']) {
        return None;
    }
    let mut parts = project.split('/').filter(|p| !p.is_empty());
    let (owner, repo) = (parts.next()?, parts.next()?);
    Some(format!("{owner}/{repo}").to_ascii_lowercase())
}

/// The abandoned worktrees of online machines, by `owner/repo`.
fn abandoned(snap: &Snapshot) -> BTreeMap<String, Vec<Left>> {
    let mut out: BTreeMap<String, Vec<Left>> = BTreeMap::new();
    for m in snap.machines.iter().filter(|m| m.online) {
        for wt in &m.resources.worktrees {
            let repo = wt.project.as_deref().and_then(repo_of);
            if let (Some(repo), false) = (repo, wt.abandoned.is_empty()) {
                out.entry(repo).or_default().push(Left {
                    machine: m.name.clone(),
                    wt: wt.clone(),
                });
            }
        }
    }
    out
}

/// The assistant of `repo`, if a notice interrupts nothing in it: no turn runs, and it waits for
/// nobody. A command in the background is no turn: one that looks after others nearly always has
/// one that waits for them. One that its user stopped stays so.
fn free_assistant(state: &FleetState, repo: &str) -> Option<FleetSession> {
    let of_repo = |s: &SessionInfo| repo_of(&s.project).as_deref() == Some(repo);
    let id = state.registry().looks_after(of_repo, Instant::now())?;
    let snap = state.snapshot();
    let mut found = snap.sessions.iter().filter(|s| s.info.session_id == id);
    found
        .find(|s| {
            let only_waits = state.registry().only_waits(&s.machine, &s.info);
            s.offline_since.is_none() && idle(s, only_waits)
        })
        .cloned()
}

fn idle(s: &FleetSession, only_waits: bool) -> bool {
    s.info.needs_you.is_none() && at_rest(s, only_waits)
}

/// Whether `s` runs, but no turn of it does, and it asks nobody anything.
fn at_rest(s: &FleetSession, only_waits: bool) -> bool {
    let i = &s.info;
    i.moving.is_none()
        && !covers::asks(i)
        && !matches!(i.state, SessionState::Failed | SessionState::Stopped)
        // Without a status it sleeps: older agents would wake it for this.
        && match i.status {
            Some(SessionStatus::Idle | SessionStatus::Unknown) => {
                let kind = i.activity.as_ref().map(|a| a.kind);
                only_waits || kind != Some(ActivityKind::Active)
            }
            Some(SessionStatus::Busy) => only_waits,
            _ => false,
        }
}

/// `text` from a machine's report (a folder's or branch's name can hold anything), so that it can
/// neither end the message or its code span nor start a line of its own.
pub(super) fn plain(text: &str) -> String {
    let safe = |c: char| match c {
        '<' | '>' | '&' | '`' => '?',
        c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => '?',
        c => c,
    };
    let mut out: String = text.chars().take(MAX_CHARS).map(safe).collect();
    if text.chars().nth(MAX_CHARS).is_some() {
        out.push('…');
    }
    out
}

/// The words about `left`, which are all of `repo`.
fn about_worktrees(repo: &str, left: &[Left], now_ms: u64) -> String {
    let (n, repo) = (left.len(), plain(repo));
    let mut text = format!(
        "[pooltime] This automatic notice is from pooltime, not from your user. {} of {repo} {} \
         something that may be saved nowhere else, and no session has {} any more:\n",
        if n == 1 {
            "A worktree".to_owned()
        } else {
            format!("{n} worktrees")
        },
        if n == 1 { "holds" } else { "hold" },
        if n == 1 { "it" } else { "them" },
    );
    for l in left.iter().take(MAX_NAMED) {
        text.push_str(&l.line(now_ms));
        text.push('\n');
    }
    if n > MAX_NAMED {
        text.push_str(&format!(
            "- and {} more, which you hear of another day\n",
            n - MAX_NAMED
        ));
    }
    if left
        .iter()
        .any(|l| l.wt.abandoned.iter().any(|a| a == LOST))
    {
        text.push_str(
            "Where it says that git no longer knows a folder, git commands run in it answer for the \
             project's main checkout (unless there is a repository inside it, so look for a `.git` \
             first): read its files instead, and delete the folder only once nothing in it is worth \
             keeping. For the others:\n",
        );
    }
    text.push_str(
        "Find out what each one is (`git status --ignored`, `git log HEAD --not --remotes`, `git \
         diff HEAD`; `pooltime ssh <machine> --` reaches the others) and clean up what you can. Work \
         worth keeping: save it on a pushed branch or in a draft pull request, after reading it for \
         anything private. Remove a worktree (`git worktree remove`, without --force) only once all \
         of it is on the remote, nothing runs in it and no other session took it over. A clean `git \
         status` is not enough, as git deletes these without a word: ignored files such as a `.env`; \
         a repo in it, be it at its top in place of its own `.git` file, or a repo inside any of its \
         folders; files that git lists nowhere, as in a broken repo; files in the folder of a submodule that isn't checked out, \
         which `git status` doesn't show; commits on a detached HEAD, or that only a ref in \
         `refs/worktree` has, or that were left there where git keeps no history of it; edits it was told to overlook (`git ls-files -v` marks those \
         files `S` or in lower case); and a paused rebase, merge or bisect with the changes it set \
         aside. Never throw away unsaved work or such a file by yourself, nor a worktree where you \
         can't explain what is said of it above: ask your user. You hear of each worktree once, \
         unless it changes. No reply needed.",
    );
    text
}

/// What precedes the time of an attempt to ask an idle session that didn't reach it.
const FAILED: &str = "failed:";

/// Since when `s` did nothing, if that is [`IDLE`] and it can be asked to go: it is done or idle in
/// a worktree of its own, and nothing speaks for keeping it (it waits for its user, is pinned, has a
/// schedule, keeps a board as a project's assistant does). An automated one goes by itself.
fn did_nothing_since(s: &FleetSession, now_ms: u64) -> Option<u64> {
    let i = &s.info;
    let activity = i.activity.as_ref();
    let since = match (i.state, activity.map(|a| a.kind)) {
        (SessionState::Done, None) if i.finished() => i.finished_at,
        (SessionState::Working | SessionState::Unknown, Some(ActivityKind::Idle)) => {
            activity.and_then(|a| a.since)
        }
        _ => None,
    }?;
    let waits = covers::asks(i)
        || i.needs.is_some()
        || i.needs_you.is_some()
        || i.with.is_some()
        || i.dialogs
        || i.dialog.is_some()
        || i.dialog_hook.is_some()
        || !i.prompt_hooks.is_empty()
        || matches!(i.status, Some(SessionStatus::Busy | SessionStatus::Waiting));
    let stays = i.pinned
        || i.moving.is_some()
        || i.automated.is_some()
        || i.board.is_some()
        // Its machine has to say that it has none.
        || i.scheduled != Some(false)
        || activity.is_some_and(|a| a.wake.is_some());
    let has_worktree = i.cwd.contains("/.claude/worktrees/") && i.cleaned.is_none();
    let can_be_asked = s.offline_since.is_none() && !i.degraded && !i.job_id.is_empty();
    let long = now_ms.saturating_sub(since) >= IDLE.as_millis() as u64;
    (long && has_worktree && can_be_asked && !waits && !stays).then_some(since)
}

/// The words to a session that did nothing for `idle_ms`.
fn about_idle(s: &SessionInfo, idle_ms: u64) -> String {
    format!(
        "[pooltime] This automatic notice is from pooltime, not from your user. You did nothing for \
         {}, and your worktree `{}` is still here. Your user wants sessions that are done to save \
         their work and go, as it is soon out of date.\n\
         1. Save what is worth keeping where it lasts: commit it and push the branch (unfinished work \
         as a draft pull request), and put open ends in the project's issue tracker. Read it for \
         anything private first. Look at `git status --ignored` too, and for a paused rebase or \
         merge: removing you can delete the whole folder, with all that is only there.\n\
         2. Then remove yourself: the `fleet_remove` tool with your own id (`echo \
         $CLAUDE_CODE_SESSION_ID`). That is final, so make it the last thing you do.\n\
         If your user has to decide something first (work you would throw away, a `.env` that is \
         nowhere else, something only they can finish), ask them with AskUserQuestion and wait. If \
         you have a schedule (see `CronList`), or something else speaks for keeping you, say what in a \
         sentence and stay. If your user has written to you since, ignore this. You are asked once, \
         and again only after you worked and then did nothing for another 3 days.",
        crate::util::human_duration(Duration::from_millis(idle_ms)),
        plain(&s.cwd),
    )
}

/// The dialog of `s` that nobody can answer any more, where the session may ask again: not one that was
/// stopped, or is about to move.
fn ended_dialog(s: &FleetSession) -> Option<&str> {
    let i = &s.info;
    let stays = i.moving.is_some()
        || matches!(i.state, SessionState::Failed | SessionState::Stopped)
        || s.offline_since.is_some()
        || i.degraded
        || i.job_id.is_empty();
    i.dialog.as_deref().filter(|_| i.dialog_ended && !stays)
}

/// The words to a session with such a dialog.
const ASK_AGAIN: &str =
    "[pooltime] This automatic notice is from pooltime, not from your user. Your process ended while \
     your question dialog (AskUserQuestion) was open. That dialog is gone, and your user has not \
     answered it: take nothing for their answer, this notice neither. If you still need the answer, \
     ask the same again now with AskUserQuestion, and do nothing before it that waits for the answer. \
     If you don't, go on with your work. No reply needed.";

/// Tells them.
struct Teller {
    /// The dialogs that had ended at the last look, by their sessions.
    ended: Mutex<HashMap<String, String>>,
    told: Told,
    wait: Duration,
    /// Per machine, the idle session asked last, and when.
    asked: Mutex<HashMap<String, (String, u64)>>,
}

impl Teller {
    fn new(told: Told, wait: Duration) -> Teller {
        Teller {
            ended: Mutex::default(),
            told,
            wait,
            asked: Mutex::default(),
        }
    }

    /// The machines where the idle session asked last still runs: it is at it, or waits for its
    /// user. For a day at most.
    fn at_it(&self, snap: &Snapshot, now_ms: u64) -> HashSet<String> {
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        asked.retain(|_, (_, at)| now_ms.saturating_sub(*at) < DAY.as_millis() as u64);
        let runs = |machine: &str, id: &str| {
            let its = |s: &&FleetSession| s.machine == machine && s.info.session_id == id;
            (snap.sessions.iter().find(its)).is_some_and(|s| s.info.status.is_some())
        };
        let still = asked.iter().filter(|(m, (id, _))| runs(m, id));
        still.map(|(m, _)| m.clone()).collect()
    }
}

impl Teller {
    /// Tell the assistants of the worktrees they haven't heard of. A project without exactly one
    /// assistant is left alone, and so is an assistant at work: the next look tries again.
    async fn look(&self, state: &FleetState, now_ms: u64) -> anyhow::Result<()> {
        // One notice each: whoever got one is at work now, though its machine hasn't said so yet.
        let mut had_one = HashSet::new();
        for (repo, left) in abandoned(&state.snapshot()) {
            let scope = format!("project:{repo}");
            let lately = |at: u64| now_ms.saturating_sub(at) < DAY.as_millis() as u64;
            if self.told.get(&scope)?.is_some_and(|(_, at)| lately(at)) {
                continue;
            }
            let (mut new, mut still) = (Vec::new(), Vec::new());
            for l in left {
                match self.told.get(&l.about())? {
                    Some((version, at)) if version == l.version() => {
                        if !lately(at) {
                            still.push((l.about(), version));
                        }
                    }
                    _ => new.push(l),
                }
            }
            // Kept for as long as it is there.
            if !still.is_empty() {
                self.told.put(&still, now_ms)?;
            }
            if new.is_empty() {
                continue;
            }
            // As it is now: telling the one before may have taken a while.
            let Some(to) = free_assistant(state, &repo) else {
                continue;
            };
            if !may_be_told(state, &to.info).await {
                continue;
            }
            if !had_one.insert(to.info.session_id.clone()) {
                continue;
            }
            // Kept before it goes, so that a database that takes no writes never means the same
            // notice every few minutes. The ones only counted come another day.
            let named = new.iter().take(MAX_NAMED);
            let mut told: Vec<_> = named.map(|l| (l.about(), l.version())).collect();
            told.push((scope, String::new()));
            self.told.put(&told, now_ms)?;
            let text = about_worktrees(&repo, &new, now_ms);
            if self.tell(state, &to, &text, false).await {
                tracing::info!(session = %to.info.session_id, worktrees = new.len(), "told an assistant of abandoned worktrees");
            } else {
                self.told.forget(&told)?;
            }
        }
        Ok(())
    }

    /// Ask the sessions that did nothing for [`IDLE`] to save their work and remove themselves: one
    /// at a time on each machine, as it may have to be started for it. Each once, until it has done
    /// something since; one that couldn't be asked again after a day.
    async fn ask_idle(&self, state: &FleetState, now_ms: u64) -> anyhow::Result<()> {
        let day = DAY.as_millis() as u64;
        let snap = state.snapshot();
        let mut skip = self.at_it(&snap, now_ms);
        let Some(of_lists) = super::lists::assistants(state).await else {
            return Ok(());
        };
        let mut quiet: Vec<(u64, FleetSession)> = (snap.sessions.into_iter())
            .filter(|s| !of_lists.has(&s.info))
            .filter_map(|s| Some((did_nothing_since(&s, now_ms)?, s)))
            .collect();
        quiet.sort_by_key(|(since, _)| *since);
        for (since, s) in quiet {
            if skip.contains(&s.machine) {
                continue;
            }
            let about = format!("idle:{}", s.info.session_id);
            if let Some((version, at)) = self.told.get(&about)? {
                let (again, last) = match version.strip_prefix(FAILED) {
                    Some(tried) => (true, tried.parse().unwrap_or(at)),
                    None => (false, version.parse().unwrap_or(at)),
                };
                // The day it was asked is what it did about that.
                let goes = if again { now_ms } else { since } > last.saturating_add(day);
                if !goes {
                    if now_ms.saturating_sub(at) >= day {
                        self.told.put(&[(about, version)], now_ms)?;
                    }
                    continue;
                }
            }
            // As it is now: asking the one before may have taken a while.
            let id = &s.info.session_id;
            let snap = state.snapshot();
            let mut now = snap.sessions.iter().filter(|s| s.info.session_id == *id);
            if !now.any(|n| n.machine == s.machine && did_nothing_since(n, now_ms) == Some(since)) {
                continue;
            }
            let of_lists = super::lists::assistants(state).await;
            if of_lists.is_none_or(|l| l.has(&s.info)) {
                continue;
            }
            skip.insert(s.machine.clone());
            // Kept before it goes, as in [`Teller::look`].
            let asked = (about.clone(), now_ms.to_string());
            self.told.put(&[asked], now_ms)?;
            let text = about_idle(&s.info, now_ms.saturating_sub(since));
            let told = self.tell(state, &s, &text, true).await;
            // One slow to start may come up yet. One that runs and can't be told holds up nobody.
            if told || s.info.status.is_none() {
                let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
                asked.insert(s.machine.clone(), (id.clone(), now_ms));
            }
            if told {
                tracing::info!(session = %id, "asked an idle session to save its work and go");
            } else {
                tracing::info!(session = %id, "an idle session couldn't be asked to go; again in a day");
                let failed = (about, format!("{FAILED}{now_ms}"));
                self.told.put(&[failed], now_ms)?;
            }
        }
        Ok(())
    }

    /// Tell the sessions whose process ended with a dialog open to ask again: each once for a dialog,
    /// and not twice within a day, as the next one may end the same way. Not at the first look: the
    /// session may be about to go on, or its user to stop it.
    async fn ask_again(&self, state: &FleetState, now_ms: u64) -> anyhow::Result<()> {
        let ended = |snap: Snapshot| -> HashMap<String, String> {
            let all = snap.sessions.iter();
            all.filter_map(|s| Some((s.info.session_id.clone(), ended_dialog(s)?.to_owned())))
                .collect()
        };
        let now = ended(state.snapshot());
        let before = {
            let mut last = self.ended.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *last, now.clone())
        };
        for (id, dialog) in now {
            if before.get(&id) != Some(&dialog) {
                continue;
            }
            let about = format!("dialog:{id}");
            if let Some((last, at)) = self.told.get(&about)? {
                if last == dialog || now_ms.saturating_sub(at) < DAY.as_millis() as u64 {
                    continue;
                }
            }
            // As it is now: telling the one before may have taken a while.
            let snap = state.snapshot();
            let mut its = snap.sessions.iter().filter(|s| s.info.session_id == id);
            let Some(s) = its.find(|s| ended_dialog(s) == Some(&dialog)) else {
                continue;
            };
            if !may_be_told(state, &s.info).await {
                continue;
            }
            // Kept before it goes, as in [`Teller::look`].
            let told = [(about, dialog)];
            self.told.put(&told, now_ms)?;
            if self.tell(state, s, ASK_AGAIN, true).await {
                tracing::info!(session = %id, "told a session to ask again: its process ended with its dialog open");
            } else {
                self.told.forget(&told)?;
            }
        }
        Ok(())
    }

    /// Send `text` to `to`, starting it if it sleeps and the notice `wakes`. Whether it arrived, or
    /// may have: it is never sent twice.
    async fn tell(&self, state: &FleetState, to: &FleetSession, text: &str, wakes: bool) -> bool {
        // Lists that can't be read just now take nothing back.
        let still = || async {
            let of_lists = super::lists::assistants(state).await;
            of_lists.is_none_or(|l| !l.rests(&to.info))
        };
        let sent = send(state, to, text, wakes, self.wait, still).await;
        if let Err(why) = &sent {
            tracing::debug!(session = %to.info.session_id, "a notice didn't arrive: {why}");
        }
        sent.is_ok()
    }
}

/// Whether pooltime may tell `s` something: not an assistant that its owner paused or turned off.
async fn may_be_told(state: &FleetState, s: &SessionInfo) -> bool {
    let of_lists = super::lists::assistants(state).await;
    of_lists.is_some_and(|l| !l.rests(s))
}

/// Why nothing can be sent to a session: its machine takes no messages from others.
pub(super) const NO_MESSAGES: &str = "its machine takes no messages for it";
/// Why something did not arrive: its machine never took it.
pub(super) const NOT_FETCHED: &str = "its machine did not fetch it";
/// How often it is asked whether a notice that no machine fetched yet is still to go.
const ASK_EVERY: Duration = Duration::from_secs(1);

/// Send `text` to `to` as pooltime, starting it if it sleeps and `wakes`; within `wait`, and only while
/// it is `still` to go. Fails where it surely did not arrive.
pub(super) async fn send<F: std::future::Future<Output = bool>>(
    state: &FleetState,
    to: &FleetSession,
    text: &str,
    wakes: bool,
    wait: Duration,
    still: impl Fn() -> F,
) -> Result<(), String> {
    let takes = (state.registry()).has_capability(&to.machine, capability::PEERS_INBOUND);
    let to_session = state.registry().runs_as(&to.machine, &to.info);
    let (Some(profile), true) = (to.info.profile.clone(), takes) else {
        return Err(NO_MESSAGES.into());
    };
    let to_session = to_session.ok_or("another session goes by its id there")?;
    let command = Command::PeerDeliver {
        profile,
        to_session,
        from_machine: to.machine.clone(),
        from_session: FROM.to_owned(),
        from_name: "pooltime".to_owned(),
        hop: 1,
        // The machine's agent fills in its own socket.
        line: line::notice(Path::new("/pooltime"), "pooltime", "bypass", text),
        wakes,
    };
    let queued = (state.registry()).enqueue(&to.machine, command, Instant::now());
    let (id, mut answer) = queued.map_err(|e| e.to_string())?;
    let until = tokio::time::Instant::now() + wait;
    let mut fetched = false;
    let answer = loop {
        let step = until.min(tokio::time::Instant::now() + ASK_EVERY);
        if let Ok(a) = tokio::time::timeout_at(step, &mut answer).await {
            break a.ok();
        }
        if step == until {
            break None;
        }
        if !fetched && !still().await {
            if state.registry().take_back(&id) {
                return Err("it is not to go any more".into());
            }
            // Its machine has it: what it says of it counts.
            fetched = true;
        }
    };
    match answer {
        Some(r) if r.ok => Ok(()),
        Some(r) => {
            let why = r.error.unwrap_or_default();
            match why.contains("may still arrive") {
                true => Ok(()),
                false => Err(why),
            }
        }
        // Its machine never fetched it, or has it and may still pass it on.
        None => match state.registry().cancel(&id) {
            true => Err(NOT_FETCHED.into()),
            false => Ok(()),
        },
    }
}

/// Look every [`LOOK_EVERY`] until the server goes. Needs a tokio runtime.
pub fn spawn(state: &Arc<FleetState>) {
    let weak = Arc::downgrade(state);
    let db = state.settings.fleet_db.clone();
    tokio::spawn(async move {
        let told = match Told::open(db.as_deref(), crate::util::now_ms()) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("sessions get no notices from the server: {e:#}");
                return;
            }
        };
        if let Some(state) = weak.upgrade() {
            flags::spawn(&state, told.clone());
        }
        let teller = Teller::new(told, WAIT);
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let Some(state) = weak.upgrade() else { return };
            if let Err(e) = teller.look(&state, crate::util::now_ms()).await {
                tracing::warn!("notices to sessions: {e:#}");
            }
            if let Err(e) = teller.ask_again(&state, crate::util::now_ms()).await {
                tracing::warn!("notices to sessions whose dialog ended: {e:#}");
            }
            if let Err(e) = teller.ask_idle(&state, crate::util::now_ms()).await {
                tracing::warn!("notices to idle sessions: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests;
