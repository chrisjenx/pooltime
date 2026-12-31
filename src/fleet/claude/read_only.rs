//! A session that can only read: an assistant whose owner hasn't approved it yet, or paused it or turned
//! it off. Claude Code itself holds it to that, by the flags it starts with: it is given no tool that runs
//! a command, writes a file, goes to the web, starts an agent or messages a session, and no MCP server but
//! the fleet's own, which has its own say on what such a session may call. So nothing that it reads can
//! talk it into more.
//!
//! The flags are in the job's `respawnFlags`, so every restart has them: after a message, a reboot, a
//! newer Claude Code or another model. A move starts the session anew without them, so one that can only
//! read is not moved ([`REFUSES_MOVE`]).

use anyhow::{bail, Result};
use serde_json::{json, Value};

use super::jobfiles::valid_job_id;
use super::model::{flag_value, with_flag};
use super::ClaudeCli;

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

impl ClaudeCli {
    /// Whether session `session_id` can only read, by its job's file.
    pub async fn only_reads(&self, session_id: &str) -> Result<bool> {
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let read = move || {
            let job = super::peek::job_for_session(&dir, &sid)?;
            super::state::read(&dir, &job)
        };
        let job = tokio::task::spawn_blocking(read).await?;
        Ok(job.is_some_and(|j| is_on(&j.respawn_flags)))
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
        let (job, on) = (row.job_id, only.is_some());
        if !valid_job_id(&job) {
            bail!("invalid job id");
        }
        // Asked again, since the answer got lost: it works already.
        if !on && !row.read_only && running {
            return Ok(());
        }
        if running {
            self.stop(&job).await?;
        }
        let (dir, j) = (self.resolved_config_dir(), job.clone());
        let say = say.map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            super::jobfiles::set_read_only(&dir, &j, only.as_deref())?;
            let is = super::state::read(&dir, &j).map(|s| is_on(&s.respawn_flags));
            if is != Some(on) {
                bail!("the session's restart flags could not be changed: it stays stopped");
            }
            match say {
                Some(text) if !on => super::jobfiles::queue_prompt(&dir, &j, &text),
                _ => Ok(()),
            }
        })
        .await??;
        if !on {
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
}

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
