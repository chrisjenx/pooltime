//! A session that can only read: an assistant whose owner hasn't approved it yet, or paused it or turned
//! it off. Claude Code itself holds it to that, by the flags it starts with: it is given no tool that runs
//! a command, writes a file, goes to the web, starts an agent or messages a session, and no MCP server but
//! the fleet's own, which has its own say on what such a session may call. So nothing that it reads can
//! talk it into more.
//!
//! The flags are in the job's `respawnFlags`, so every restart has them: after a message, a reboot, a
//! newer Claude Code or another model. Claude Code rewrites that file, so they are also noted in one of
//! pooltime's own beside it ([`jobfiles::note_read_only`]): each start and each listing goes by that, and
//! puts them back when they are gone. A move starts the session anew without them, so one that can only
//! read is not moved ([`REFUSES_MOVE`]).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{bail, Result};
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
const END_WAIT: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(10)
};
const END_RETRY: Duration = Duration::from_millis(25);
/// How long after its stop one whose work was over has ended: of that Claude Code writes nothing.
const QUIET: Duration = Duration::from_secs(1);
/// How often it is stopped and given its flags before that is given up.
const TRIES: usize = 3;

/// Before job `job` starts: one that is to be held to reading has the flags for it, put back when they
/// got lost. Fails when that can't be told.
pub(super) fn before_start(config_dir: &Path, job: &str) -> Result<()> {
    let Some(only) = jobfiles::noted_read_only(config_dir, job)? else {
        return Ok(());
    };
    let is_held = || state::read(config_dir, job).is_some_and(|s| is_on(&s.respawn_flags));
    if is_held() {
        return Ok(());
    }
    tracing::warn!(%job, "a session that can only read had lost the flags for it: put back before it starts");
    jobfiles::set_read_only(config_dir, job, Some(&only))?;
    if !is_held() {
        bail!("the session may only read, and the flags for that don't stay: it is not started");
    }
    Ok(())
}

/// A pass of [`ClaudeCli::hold_pass`] runs; over when it is dropped.
struct Pass;
static PASS: AtomicBool = AtomicBool::new(false);

impl Drop for Pass {
    fn drop(&mut self) {
        PASS.store(false, Ordering::Release);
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
        let _turn = super::lock::wait(&key).await?;
        super::lock::refuse_if_moving(&[session_id, &key])?;
        if super::lock::is_restarting(&key) {
            bail!("the session is just being restarted: try again in a moment");
        }
        let (row, running) = self.session_row(session_id).await?;
        let (job, on) = (row.job_id.clone(), only.is_some());
        if !valid_job_id(&job) {
            bail!("invalid job id");
        }
        // First: whatever comes of the rest, it starts with all its tools only once it may.
        let (dir, j, o) = (self.resolved_config_dir(), job.clone(), only.clone());
        tokio::task::spawn_blocking(move || jobfiles::note_read_only(&dir, &j, o.as_deref()))
            .await??;
        // Asked again, since the answer got lost: it works already.
        if !on && !row.read_only && running {
            return Ok(());
        }
        self.stop_with(&row, running, only).await?;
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
        row: &SessionInfo,
        mut running: bool,
        only: Option<Vec<String>>,
    ) -> Result<()> {
        let (job, dir) = (&row.job_id, self.resolved_config_dir());
        for _ in 0..TRIES {
            // One that is just starting has no process yet.
            let state = state::read(&dir, job).and_then(|s| s.state);
            if running || state.as_deref() != Some("stopped") {
                self.stop(job).await?;
                self.wait_ended(&row.session_id, job).await?;
            }
            let (d, j, o) = (dir.clone(), job.clone(), only.clone());
            tokio::task::spawn_blocking(move || jobfiles::set_read_only(&d, &j, o.as_deref()))
                .await??;
            let now = self.session_row(&row.session_id).await?;
            running = now.1;
            if !running && now.0.read_only == only.is_some() {
                return Ok(());
            }
            tracing::warn!(
                session = %row.session_id, read_only = only.is_some(), running,
                "what a session can do was changed, and is not so: once more"
            );
        }
        bail!("it can't be told whether the session can only read: its restart flags don't stay")
    }

    /// Wait until Claude Code is done with the session, which was just told to stop: the last that it writes
    /// is that the session was stopped.
    async fn wait_ended(&self, session_id: &str, job: &str) -> Result<()> {
        let (dir, since) = (self.resolved_config_dir(), tokio::time::Instant::now());
        loop {
            let state = state::read(&dir, job).and_then(|s| s.state);
            let over = match state.as_deref() {
                Some("stopped") => return Ok(()),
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

    /// With each listing: a session that is to be held to reading and isn't by its flags, which got lost
    /// since, is stopped and gets them again. In the background, one pass at a time.
    pub fn hold_pass<'a>(
        &self,
        sessions: impl IntoIterator<Item = &'a SessionInfo>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let dir = self.resolved_config_dir();
        let lost = |s: &&SessionInfo| {
            !s.read_only
                && valid_job_id(&s.job_id)
                && !matches!(jobfiles::noted_read_only(&dir, &s.job_id), Ok(None))
        };
        let lost = sessions.into_iter().filter(lost);
        let lost: Vec<String> = lost.map(|s| s.session_id.clone()).collect();
        if lost.is_empty() || PASS.swap(true, Ordering::AcqRel) {
            return None;
        }
        let (cli, pass) = (self.clone(), Pass);
        Some(tokio::spawn(async move {
            let _pass = pass;
            for id in lost {
                if let Err(e) = cli.hold_again(&id).await {
                    tracing::warn!(session = %id, "a session that can only read isn't held to that: {e:#}");
                }
            }
        }))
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
        // Its owner may have let it work since.
        let only = jobfiles::noted_read_only(&self.resolved_config_dir(), &row.job_id)?;
        if row.read_only || only.is_none() {
            return Ok(());
        }
        tracing::warn!(session = %row.session_id, running, "a session that can only read had lost the flags for it: it is stopped and gets them again");
        self.stop_with(&row, running, only).await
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
