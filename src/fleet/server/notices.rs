//! What the server tells sessions of its own accord, as pooltime and never as the owner: a
//! project's assistant hears of the worktrees nobody works in any more
//! ([`crate::fleet::proto::WorktreeInfo::abandoned`]). What was told is kept, so that a restart
//! of the server doesn't say it again.

use std::collections::{BTreeMap, HashSet};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};

use super::{covers, FleetState};
use crate::fleet::peers::line;
use crate::fleet::proto::{
    capability, ActivityKind, Command, FleetSession, SessionInfo, SessionState, SessionStatus,
    Snapshot, WorktreeInfo,
};

const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// A project's assistant hears of its worktrees at most this often.
const DAY: Duration = Duration::from_secs(24 * 3600);
/// How long what was told is kept once its worktree is gone.
const KEEP: Duration = Duration::from_secs(90 * 24 * 3600);
/// How long the session's machine may take: other messages may go first.
const WAIT: Duration = Duration::from_secs(90);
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
/// nobody. One that its user stopped stays so.
fn free_assistant(state: &FleetState, repo: &str) -> Option<FleetSession> {
    let of_repo = |s: &SessionInfo| repo_of(&s.project).as_deref() == Some(repo);
    let id = state.registry().looks_after(of_repo, Instant::now())?;
    let snap = state.snapshot();
    let mut found = snap.sessions.iter().filter(|s| s.info.session_id == id);
    found
        .find(|s| s.offline_since.is_none() && idle(s))
        .cloned()
}

fn idle(s: &FleetSession) -> bool {
    let i = &s.info;
    i.moving.is_none()
        && i.needs_you.is_none()
        && !covers::asks(i)
        && !matches!(i.state, SessionState::Failed | SessionState::Stopped)
        // Without a status it sleeps: older agents would wake it for this.
        && matches!(i.status, Some(SessionStatus::Idle | SessionStatus::Unknown))
        && !i
            .activity
            .as_ref()
            .is_some_and(|a| a.kind == ActivityKind::Active)
}

/// `text` from a machine's report (a folder's or branch's name can hold anything), so that it can
/// neither end the message or its code span nor start a line of its own.
fn plain(text: &str) -> String {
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
    text.push_str(
        "Find out what each one is (`git status --ignored`, `git log HEAD --not --remotes`, `git \
         diff HEAD`; `pooltime ssh <machine> --` reaches the others) and clean up what you can. Work \
         worth keeping: save it on a pushed branch or in a draft pull request, after reading it for \
         anything private. Remove a worktree (`git worktree remove`, without --force) only once all \
         of it is on the remote, nothing runs in it and no other session took it over. A clean `git \
         status` is not enough, as git deletes these without a word: ignored files such as a `.env`, or \
         a repo in an ignored folder; commits on a detached HEAD; edits it was told to overlook (`git ls-files -v` marks those \
         files `S` or in lower case); and a paused rebase, merge or bisect with the changes it set \
         aside. Never throw away unsaved work or such a file by yourself, nor a worktree where you \
         can't explain what is said of it above: ask your user. You hear of each worktree once, \
         unless it changes. No reply needed.",
    );
    text
}

/// Tells them.
struct Teller {
    told: Told,
    wait: Duration,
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
            if self.tell(state, &to, &text).await {
                tracing::info!(session = %to.info.session_id, worktrees = new.len(), "told an assistant of abandoned worktrees");
            } else {
                self.told.forget(&told)?;
            }
        }
        Ok(())
    }

    /// Send `text` to `to`. Whether it arrived, or may have: it is never sent twice.
    async fn tell(&self, state: &FleetState, to: &FleetSession, text: &str) -> bool {
        let takes = state.snapshot().machines.iter().any(|m| {
            m.name == to.machine
                && m.capabilities
                    .iter()
                    .any(|c| c == capability::PEERS_INBOUND)
        });
        let Some(profile) = to.info.profile.clone().filter(|_| takes) else {
            return false;
        };
        let command = Command::PeerDeliver {
            profile,
            to_session: to.info.session_id.clone(),
            from_machine: to.machine.clone(),
            from_session: FROM.to_owned(),
            from_name: "pooltime".to_owned(),
            hop: 1,
            // The machine's agent fills in its own socket.
            line: line::notice(Path::new("/pooltime"), "pooltime", "bypass", text),
        };
        let queued = (state.registry()).enqueue(&to.machine, command, Instant::now());
        let (id, answer) = match queued {
            Ok(q) => q,
            Err(e) => {
                tracing::debug!(session = %to.info.session_id, "a notice can't be sent now: {e}");
                return false;
            }
        };
        match tokio::time::timeout(self.wait, answer).await {
            Ok(Ok(r)) if r.ok => true,
            Ok(Ok(r)) => {
                let why = r.error.unwrap_or_default();
                tracing::debug!(session = %to.info.session_id, "a notice didn't arrive: {why}");
                why.contains("may still arrive")
            }
            // Its machine never fetched it, or has it and may still pass it on.
            _ => !state.registry().cancel(&id),
        }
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
        let teller = Teller { told, wait: WAIT };
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let Some(state) = weak.upgrade() else { return };
            if let Err(e) = teller.look(&state, crate::util::now_ms()).await {
                tracing::warn!("notices to sessions: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests;
