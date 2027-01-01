//! A session that can only read: an assistant whose owner hasn't approved it yet, or paused it or turned
//! it off. Claude Code itself holds it to that, by the flags it starts with: it is given no tool that runs
//! a command, writes a file, goes to the web, starts an agent or messages a session, and no MCP server but
//! the fleet's own, which has its own say on what such a session may call. So nothing that it reads can
//! talk it into more.
//!
//! The flags are in the job's `respawnFlags`, so every restart has them: after a message, a reboot, a
//! newer Claude Code or another model. Claude Code rewrites that file, so they are also noted in one of
//! pooltime's own beside it ([`jobfiles::note_read_only`]): each start by the agent and each listing goes by
//! that, and puts them back when they are gone. (`claude attach` in a terminal, or by a view on the same
//! machine, asks nobody: what it starts without them is stopped with the next listing.) A move starts the session anew without them, so one that can only
//! read is not moved ([`REFUSES_MOVE`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use super::jobfiles::{self, valid_job_id};
use super::model::{flag_value, with_flag};
use super::{state, ClaudeCli};
use crate::fleet::proto::SessionInfo;

/// All that it has of Claude Code's own.
const TOOLS: &str = "Read,Grep,Glob";
/// The fleet's tools that it may call without anybody's yes; the server offers it no others.
const FLEET_TOOLS: [&str; 3] = ["list_show", "list_look", "list_setup"];
/// Says to the fleet's MCP server that the session can only read, so that it offers just those. No
/// more than that: who calls is told by the machine, as ever.
pub const HEADER: &str = "x-pooltime-read-only";

/// Never read, whatever the owner's own settings let sessions read: where keys and sign-ins are.
const NOT_READ: [&str; 10] = [
    "~/.*",
    "~/.*/**",
    "~/Library/**",
    "//**/.env*",
    "//**/*.env",
    "//**/*.pem",
    "//**/*.key",
    "//**/*.p12",
    "//**/id_rsa*",
    "//**/id_ed25519*",
];

const STRICT: &str = "--strict-mcp-config";
/// The flags with a value that make it so.
const VALUED: [&str; 6] = [
    "--setting-sources",
    "--tools",
    "--mcp-config",
    "--permission-mode",
    "--allowedTools",
    "--settings",
];

pub const REFUSES_REWIND: &str =
    "the session is an assistant that can only read for now: it can't be rewound";
pub const REFUSES_MOVE: &str =
    "the session is an assistant that can only read for now, and a move would undo that";

/// The flags of a session that can only read, whose one MCP server is `name` with `entry`.
pub fn flags(name: &str, mut entry: Value) -> Vec<String> {
    entry["headers"] = json!({ HEADER: "1" });
    let servers = json!({ "mcpServers": { name: entry } });
    let settings = json!({
        "enableAllProjectMcpServers": false,
        "permissions": { "deny": NOT_READ.map(|p| format!("Read({p})")) },
    });
    let allowed = FLEET_TOOLS.map(|t| format!("mcp__{name}__{t}")).join(",");
    vec![
        // Not the project's own settings: their hooks run commands.
        "--setting-sources=user".into(),
        format!("--tools={TOOLS}"),
        STRICT.into(),
        format!("--mcp-config={servers}"),
        // What would ask is refused: nobody is there to answer.
        "--permission-mode=dontAsk".into(),
        format!("--allowedTools={allowed}"),
        format!("--settings={settings}"),
    ]
}

/// Whether a session with these restart flags can only read.
pub fn is_on(flags: &[String]) -> bool {
    flag_value(flags, "--tools").as_deref() == Some(TOOLS) && flags.iter().any(|f| f == STRICT)
}

/// `flags` without those that make a session read-only, and with `only` when given.
pub(super) fn changed(flags: Vec<Value>, only: Option<&[String]>) -> Vec<Value> {
    let bare = VALUED
        .iter()
        .fold(flags, |f, name| with_flag(f, name, None));
    let bare = bare.into_iter().filter(|f| f.as_str() != Some(STRICT));
    let only = only.unwrap_or_default().iter().cloned().map(Value::String);
    bare.chain(only).collect()
}

/// How long a session may take to end, and how often its file is looked at meanwhile.
const END_WAIT: Duration = Duration::from_secs(10);
const END_RETRY: Duration = Duration::from_millis(25);
/// How long after its stop one whose work was over has ended: of that Claude Code mostly writes nothing.
const QUIET: Duration = Duration::from_secs(1);
/// How often it is stopped and given its flags before that is given up.
const TRIES: usize = 3;

/// How long a session that could not be held is left before the next try.
const AGAIN: Duration = Duration::from_secs(60);

/// The sessions [`ClaudeCli::hold_pass`] sees to, by profile folder.
static LOST: LazyLock<Mutex<HashSet<(PathBuf, String)>>> = LazyLock::new(Default::default);

fn seen_to() -> std::sync::MutexGuard<'static, HashSet<(PathBuf, String)>> {
    LOST.lock().unwrap_or_else(|p| p.into_inner())
}

/// One of them, until it is dropped.
struct Lost((PathBuf, String));

impl Lost {
    fn take(dir: &Path, session: &str) -> Option<Lost> {
        let of = (dir.to_owned(), session.to_owned());
        // Built only when it was free: one made and dropped here would free the one held, and wait for
        // the lock that this holds.
        let is_free = seen_to().insert(of.clone());
        is_free.then(|| Lost(of))
    }
}

impl Drop for Lost {
    fn drop(&mut self) {
        seen_to().remove(&self.0);
    }
}

impl ClaudeCli {
    /// Whether session `session_id` can only read, or is to, by its job's files.
    pub async fn only_reads(&self, session_id: &str) -> Result<bool> {
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let read = move || {
            let job = super::peek::job_for_session(&dir, &sid)?;
            // What can't be read may say so.
            let noted = !matches!(jobfiles::noted_read_only(&dir, &job), Ok(None));
            Some(noted || is_on(&state::read(&dir, &job)?.respawn_flags))
        };
        Ok(tokio::task::spawn_blocking(read).await? == Some(true))
    }

    /// Stop the session and give it the flags `only`, with which it can only read; or, without them, take
    /// them away and start it, with `say` as its next message. When it can't be told that the flags are as
    /// they should be, the session stays stopped.
    pub async fn set_read_only(
        &self,
        session_id: &str,
        only: Option<Vec<String>>,
        say: Option<&str>,
    ) -> Result<()> {
        let key = self.canonical_id(session_id).await;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let since = tokio::time::Instant::now();
        let _turn = super::lock::wait(&key).await?;
        // A restart can outlast the answer that it was begun; its end is waited for with what is left of
        // the same time, so that the server still gets its answer.
        let left = super::lock::WAIT.saturating_sub(since.elapsed());
        super::lock::wait_restarts(&key, left).await?;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        let (row, running) = self.session_row(session_id).await?;
        let (job, on) = (row.job_id.clone(), only.is_some());
        if !valid_job_id(&job) {
            bail!("invalid job id");
        }
        // First: whatever comes of the rest, it starts with all its tools only once it may.
        let (dir, j, o) = (self.resolved_config_dir(), job.clone(), only.clone());
        let note = move || jobfiles::note_read_only(&dir, &j, o.as_deref());
        let noted = tokio::task::spawn_blocking(note).await?;
        // One that is to be held is stopped all the same.
        let noted = match on {
            true => noted,
            false => Ok(noted?),
        };
        // Asked again, since the answer got lost: it works already.
        if !on && !row.read_only && !row.degraded && running {
            return Ok(());
        }
        self.stop_with(&row.session_id, &job, running, only).await?;
        noted?;
        if !on {
            if let Some(text) = say {
                let (dir, j, text) = (self.resolved_config_dir(), job.clone(), text.to_owned());
                tokio::task::spawn_blocking(move || jobfiles::queue_prompt(&dir, &j, &text))
                    .await??;
            }
            let marked = super::lock::restarting(&key);
            super::model::note_reply(&key);
            let cli = self.clone();
            let restart = tokio::spawn(async move {
                let _marked = marked;
                cli.respawn(&job).await
            });
            if let Ok(done) = tokio::time::timeout(super::actions::RESTART_WAIT, restart).await {
                done??;
            }
        }
        tracing::info!(session = %row.session_id, read_only = on, "what a session can do was changed");
        Ok(())
    }

    /// Stop the session and give it the flags `only`, or take those away. Claude Code reads `state.json`
    /// as it ends a session and writes its copy back, also after `claude stop` returned: flags written
    /// in between would be gone. So that is waited for, and a new listing has to show them.
    async fn stop_with(
        &self,
        session_id: &str,
        job: &str,
        mut running: bool,
        only: Option<Vec<String>>,
    ) -> Result<()> {
        let dir = self.resolved_config_dir();
        for _ in 0..TRIES {
            // One that is just starting has no process yet.
            let state = state::read(&dir, job).and_then(|s| s.state);
            if running || state.as_deref() != Some("stopped") {
                self.stop(job).await?;
                self.wait_ended(session_id, job).await?;
            }
            let (d, j, o) = (dir.clone(), job.to_owned(), only.clone());
            tokio::task::spawn_blocking(move || jobfiles::set_read_only(&d, &j, o.as_deref()))
                .await??;
            let now = self.session_row(session_id).await?;
            running = now.1;
            if !running && now.0.read_only == only.is_some() {
                return Ok(());
            }
            tracing::warn!(
                session = %session_id, read_only = only.is_some(), running,
                "what a session can do was changed, and is not so: once more"
            );
        }
        bail!("it can't be told whether the session can only read: its restart flags don't stay")
    }

    /// Wait until Claude Code is done with the session, which was just told to stop: it writes that the
    /// session was stopped, and has no process for it. The last words of that can come after the first.
    async fn wait_ended(&self, session_id: &str, job: &str) -> Result<()> {
        let (dir, since) = (self.resolved_config_dir(), tokio::time::Instant::now());
        loop {
            let state = state::read(&dir, job).and_then(|s| s.state);
            let over = match state.as_deref() {
                Some("stopped") => true,
                Some("done" | "failed") => since.elapsed() >= QUIET,
                _ => false,
            };
            let late = since.elapsed() >= END_WAIT;
            if (over || late) && !self.session_row(session_id).await?.1 {
                return Ok(());
            }
            if late {
                bail!("the session was told to stop and goes on: what it can do is as it was");
            }
            tokio::time::sleep(END_RETRY).await;
        }
    }

    /// Before job `job` starts: one that is to be held to reading has the flags for it, put back when they
    /// got lost (and stopped first, should it run). Fails when it can't be told that it has them.
    pub(crate) async fn before_start(&self, job: &str) -> Result<()> {
        let (dir, j) = (self.resolved_config_dir(), job.to_owned());
        let look = move || {
            let only = jobfiles::noted_read_only(&dir, &j)?;
            anyhow::Ok(only.map(|only| (only, state::read(&dir, &j))))
        };
        let Some((only, state)) = tokio::task::spawn_blocking(look).await?? else {
            return Ok(());
        };
        let state = state.context("the session may only read, and its file can't be read")?;
        if is_on(&state.respawn_flags) {
            return Ok(());
        }
        tracing::warn!(%job, "a session that can only read had lost the flags for it: put back before it starts");
        let id = state.session_id.unwrap_or_else(|| job.to_owned());
        let running = self.session_row(&id).await?.1;
        self.stop_with(&id, job, running, Some(only)).await
    }

    /// With each listing: a session that is to be held to reading and isn't by its flags, which got lost
    /// since, is stopped and gets them again, in the background.
    pub fn hold_pass<'a>(
        &self,
        sessions: impl IntoIterator<Item = &'a SessionInfo>,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        let dir = self.resolved_config_dir();
        let is_lost = |s: &&SessionInfo| {
            // A file that can't be read says nothing about its flags.
            !s.read_only
                && !s.degraded
                && !matches!(jobfiles::noted_read_only(&dir, &s.job_id), Ok(None))
        };
        let lost = sessions.into_iter().filter(is_lost);
        let lost = lost.filter_map(|s| Lost::take(&dir, &s.session_id));
        let see_to = |lost: Lost| {
            let cli = self.clone();
            tokio::spawn(async move {
                let id = &lost.0 .1;
                if let Err(e) = cli.hold_again(id).await {
                    tracing::warn!(session = %id, "a session that can only read isn't held to that: {e:#}");
                    tokio::time::sleep(AGAIN).await;
                }
            })
        };
        lost.map(see_to).collect()
    }

    async fn hold_again(&self, session_id: &str) -> Result<()> {
        let key = self.canonical_id(session_id).await;
        let _turn = super::lock::wait(&key).await?;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        // Looked at again with the next listing.
        if super::lock::is_restarting(&key) {
            return Ok(());
        }
        let (row, running) = self.session_row(session_id).await?;
        let (sid, job) = (&row.session_id, &row.job_id);
        if row.read_only || row.degraded {
            return Ok(());
        }
        let only = match jobfiles::noted_read_only(&self.resolved_config_dir(), job) {
            Ok(Some(only)) => only,
            // Its owner let it work since.
            Ok(None) => return Ok(()),
            Err(e) => {
                if running {
                    self.stop(job).await?;
                }
                return Err(e);
            }
        };
        tracing::warn!(session = %sid, running, "a session that can only read had lost the flags for it: it is stopped and gets them again");
        self.stop_with(sid, job, running, Some(only)).await
    }
}

#[cfg(test)]
mod held_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn text(flags: &[Value]) -> Vec<String> {
        flags.iter().map(|f| f.as_str().unwrap().into()).collect()
    }

    #[test]
    fn what_makes_it_read_only_goes_on_and_off_and_nothing_else_does() {
        let own: Vec<Value> = [
            "--name=a",
            "--model",
            "opus",
            "--permission-mode",
            "auto",
            r#"--settings={"enableAllProjectMcpServers":true}"#,
        ]
        .map(Value::from)
        .into();
        assert!(!is_on(&text(&own)));
        let entry = json!({"type": "http", "url": "https://fleet.example/x", "headersHelper": "h"});
        let only = flags("pooltime-fleet", entry);
        let on = changed(own, Some(&only));
        assert!(is_on(&text(&on)));
        let again = changed(on.clone(), Some(&only));
        assert_eq!(again, on, "twice is once");
        // What was there of the same flags doesn't win over them.
        let all = text(&on).join("\n");
        assert_eq!(all.matches("--permission-mode").count(), 1, "{all}");
        assert_eq!(all.matches("--settings").count(), 1, "{all}");
        assert!(!all.contains("auto"), "{all}");
        let off = changed(on, None);
        assert_eq!(text(&off), ["--name=a", "--model", "opus"]);
        assert!(!is_on(&text(&off)));
    }

    #[test]
    fn half_of_the_flags_is_not_read_only() {
        let all = flags("f", json!({}));
        for gone in ["--tools", STRICT] {
            let some = all.iter().filter(|f| !f.starts_with(gone)).cloned();
            assert!(!is_on(&some.collect::<Vec<_>>()), "without {gone}");
        }
        let wider = all.iter().map(|f| f.replace(TOOLS, "Read,Grep,Glob,Bash"));
        assert!(!is_on(&wider.collect::<Vec<_>>()));
    }
}
