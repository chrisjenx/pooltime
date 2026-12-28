//! What the server tells sessions of its own accord, as pooltime and never as the owner: a
//! project's assistant hears of the worktrees nobody works in any more
//! ([`crate::fleet::proto::WorktreeInfo::abandoned`]). What was told is kept, so that a restart
//! of the server doesn't say it again.

use std::collections::BTreeMap;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use rusqlite::{params, Connection, OptionalExtension};

use super::covers::Board;
use super::{CallError, FleetState};
use crate::fleet::peers::line;
use crate::fleet::proto::{
    capability, ActivityKind, Command, FleetSession, SessionState, SessionStatus, Snapshot,
    WorktreeInfo,
};

const LOOK_EVERY: Duration = Duration::from_secs(5 * 60);
/// A project's assistant hears of its worktrees at most this often.
const DAY: Duration = Duration::from_secs(24 * 3600);
/// How long what was told is kept.
const KEEP: Duration = Duration::from_secs(90 * 24 * 3600);
/// How long the session's machine may take: it may have to wake it.
const WAIT: Duration = Duration::from_secs(90);
/// Worktrees named in one notice.
const MAX_NAMED: usize = 10;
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
            self.wt.path,
            self.machine,
            self.wt.branch.as_deref().unwrap_or("no branch"),
            self.wt.abandoned.join(", "),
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

/// The assistant of `repo`: the one session whose live board looks after sessions of that repo in
/// its own profile, or, when none does, the one with a live board that works in it. `None` when
/// there is none, or more than one.
fn assistant<'a>(snap: &'a Snapshot, repo: &str) -> Option<&'a FleetSession> {
    let is_in = |s: &FleetSession| repo_of(&s.info.project).as_deref() == Some(repo);
    let boards: Vec<(&FleetSession, Board)> = snap
        .sessions
        .iter()
        .filter(|s| s.offline_since.is_none())
        .filter_map(|s| Some((s, Board::of(&s.info)?)))
        .collect();
    let only = |of: &dyn Fn(&(&'a FleetSession, Board)) -> bool| {
        let mut found = boards.iter().filter(|b| of(b)).map(|(s, _)| *s);
        (found.next(), found.next())
    };
    let leads = |(_, b): &(&'a FleetSession, Board)| {
        snap.sessions.iter().any(|s| is_in(s) && b.manages(&s.info))
    };
    match only(&leads) {
        (Some(s), None) => Some(s),
        (None, _) => match only(&|(s, _)| is_in(s)) {
            (Some(s), None) => Some(s),
            _ => None,
        },
        _ => None,
    }
}

/// No turn runs in it and it waits for nobody: a notice interrupts nothing.
fn idle(s: &FleetSession) -> bool {
    let i = &s.info;
    i.moving.is_none()
        && !matches!(i.state, SessionState::Blocked | SessionState::Failed)
        && !matches!(i.status, Some(SessionStatus::Busy | SessionStatus::Waiting))
        && !i
            .activity
            .as_ref()
            .is_some_and(|a| a.kind == ActivityKind::Active)
}

/// The words about `left`, which are all of `repo`.
fn about_worktrees(repo: &str, left: &[Left], now_ms: u64) -> String {
    let n = left.len();
    let mut text = format!(
        "[pooltime] This automatic notice is from pooltime, not from your user. {} of {repo} {} \
         work that isn't saved elsewhere, and no session has {} any more:\n",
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
            "- and {} more: `pooltime agent cleanup --dry-run` on the machine lists them\n",
            n - MAX_NAMED
        ));
    }
    text.push_str(
        "Find out what each one is (`git status`, `git log`, `git diff`; `pooltime ssh <machine> --` \
         reaches the others) and clean up what you can. Work worth keeping: save it on a pushed \
         branch or in a draft pull request, after reading it for anything private. Remove a \
         worktree (`git worktree remove`, without --force) only once all of it is on the remote. \
         Never throw away unsaved work by yourself: ask your user. You hear of each worktree once, \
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
        let snap = state.snapshot();
        for (repo, left) in abandoned(&snap) {
            let scope = format!("project:{repo}");
            let lately = |at: u64| now_ms.saturating_sub(at) < DAY.as_millis() as u64;
            if self.told.get(&scope)?.is_some_and(|(_, at)| lately(at)) {
                continue;
            }
            let mut new = Vec::new();
            for l in left {
                let known = self.told.get(&l.about())?;
                if known.is_none_or(|(version, _)| version != l.version()) {
                    new.push(l);
                }
            }
            let Some(to) = assistant(&snap, &repo).filter(|s| idle(s) && !new.is_empty()) else {
                continue;
            };
            if self
                .tell(state, to, &about_worktrees(&repo, &new, now_ms))
                .await
            {
                let mut told: Vec<_> = new.iter().map(|l| (l.about(), l.version())).collect();
                told.push((scope, String::new()));
                self.told.put(&told, now_ms)?;
                tracing::info!(session = %to.info.session_id, worktrees = new.len(), "told an assistant of abandoned worktrees");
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
        match state.call(&to.machine, command, self.wait).await {
            Ok(r) if r.ok => true,
            Ok(r) => {
                let why = r.error.unwrap_or_default();
                tracing::debug!(session = %to.info.session_id, "a notice didn't arrive: {why}");
                why.contains("may still arrive")
            }
            Err(CallError::Timeout) => true,
            Err(CallError::Enqueue(e)) => {
                tracing::debug!(session = %to.info.session_id, "a notice can't be sent now: {e}");
                false
            }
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
