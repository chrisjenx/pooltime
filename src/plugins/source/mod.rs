//! Where the host gets sessions from and sends actions to (D4): a fleet (the server in this
//! daemon, or the fleet this machine joined as a view) or this machine's Claude Code alone.
//!
//! Every source speaks the plugin protocol's types (`pooltime_plugin::Session`, `Machine`,
//! `Peek`), so the rest of the host never sees fleet internals.

pub mod fleet;
pub mod local;
pub mod select;

use std::sync::Arc;

use async_trait::async_trait;
use pooltime_plugin::{Machine, Peek, PushResult, Repo, Session, StartParams, StartResult};
use tokio::sync::watch;

pub use select::{open, Opened};

/// Every session and machine the source knows, at one moment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snap {
    pub sessions: Vec<Session>,
    pub machines: Vec<Machine>,
}

impl Snap {
    pub fn session(&self, session_id: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.session_id == session_id)
    }

    pub fn machine(&self, name: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.name == name)
    }

    /// The fleet's snapshot in protocol types (unknown fields pass through).
    pub fn from_fleet(s: &crate::fleet::proto::Snapshot) -> Snap {
        Snap {
            sessions: s.sessions.iter().filter_map(convert).collect(),
            machines: s.machines.iter().filter_map(convert).collect(),
        }
    }
}

/// A fleet type as its protocol twin, through JSON so every field (known or not) carries over.
pub fn convert<T: serde::Serialize, U: serde::de::DeserializeOwned>(t: &T) -> Option<U> {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| serde_json::from_value(v).ok())
}

/// What a source last saw.
#[derive(Clone, Debug, PartialEq)]
pub enum SourceState {
    /// Nothing yet.
    Starting,
    Up(Arc<Snap>),
    /// The source failed; the last good snapshot is kept by whoever follows it.
    Down(String),
}

/// A session the source does not know (`NOT_FOUND` to the plugin).
#[derive(Debug)]
pub struct NotFound(pub String);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotFound {}

/// A bad request the source refused before doing anything (`INVALID_PARAMS` to the plugin).
#[derive(Debug)]
pub struct Invalid(pub String);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Invalid {}

/// A session source. Actions return the machine that ran them.
#[async_trait]
pub trait Source: Send + Sync {
    /// `fleet-server`, `view` or `local` (`initialize.source`).
    fn kind(&self) -> &'static str;
    /// The machine the host runs on, as the source names it, when known.
    fn machine(&self) -> Option<String>;
    /// Follow the source: the latest snapshot, or why there is none.
    fn subscribe(&self) -> watch::Receiver<SourceState>;
    /// A fresh snapshot.
    async fn snapshot(&self) -> anyhow::Result<Snap>;
    /// What the session shows now. A machine that cannot peek answers `transcript: false`.
    async fn peek(&self, session_id: &str, tools: Option<u32>) -> anyhow::Result<Peek>;
    async fn reply(&self, session_id: &str, text: &str) -> anyhow::Result<String>;
    async fn stop(&self, session_id: &str) -> anyhow::Result<String>;
    async fn remove(&self, session_id: &str) -> anyhow::Result<String>;
    async fn pin(&self, session_id: &str, pinned: bool) -> anyhow::Result<String>;
    async fn rename(&self, session_id: &str, name: &str) -> anyhow::Result<String>;
    async fn start(&self, p: &StartParams) -> anyhow::Result<StartResult>;
    /// A file from `machine` (only what that machine shares: repos and temp folders).
    async fn read_file(&self, machine: &str, path: &str) -> anyhow::Result<Vec<u8>>;
    /// The repos sessions may start in, each with its machine.
    async fn repos(&self) -> anyhow::Result<Vec<Repo>>;
    /// Whether the fleet pushes events to the owner's phone. Without a fleet nothing does.
    async fn push(&self) -> anyhow::Result<PushResult> {
        Ok(PushResult::default())
    }
}

/// The peek of a session whose transcript cannot be read: only `needs` is known.
pub fn no_transcript(session_id: &str, machine: &str) -> Peek {
    Peek {
        session_id: session_id.to_owned(),
        machine: machine.to_owned(),
        transcript: false,
        ..Peek::default()
    }
}

/// A session name for a start without one: the prompt's first words.
pub fn name_from_prompt(prompt: &str) -> String {
    let mut name = String::new();
    for w in prompt.split_whitespace() {
        if name.chars().count() + w.chars().count() + 1 > 40 {
            break;
        }
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(w);
    }
    if name.is_empty() {
        let cut: String = prompt.trim().chars().take(40).collect();
        if cut.is_empty() {
            return "plugin session".into();
        }
        return cut;
    }
    name
}

/// The repos of every machine in `snap`, each tagged with its machine.
pub fn repos_of(snap: &Snap) -> Vec<Repo> {
    snap.machines
        .iter()
        .flat_map(|m| {
            m.repos.iter().map(|r| Repo {
                machine: Some(m.name.clone()),
                ..r.clone()
            })
        })
        .collect()
}

/// An aborted-on-drop background task.
pub(crate) struct Task(pub tokio::task::JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{FleetSession, MachineInfo, SessionInfo, SessionState, Snapshot};

    #[test]
    fn fleet_snapshots_convert_with_unknown_fields() {
        let mut info = SessionInfo {
            session_id: "s1".into(),
            job_id: "j1".into(),
            state: SessionState::Blocked,
            needs: Some("pick one".into()),
            ..SessionInfo::default()
        };
        info.extra
            .insert("future".into(), serde_json::json!({"x": 1}));
        let snap = Snapshot {
            machines: vec![MachineInfo {
                name: "mini-1".into(),
                online: true,
                capabilities: vec!["peek".into()],
                ..MachineInfo::default()
            }],
            sessions: vec![FleetSession {
                machine: "mini-1".into(),
                info,
                offline_since: None,
                placement: None,
            }],
            ..Default::default()
        };
        let s = Snap::from_fleet(&snap);
        let sess = s.session("s1").unwrap();
        assert_eq!(sess.machine, "mini-1");
        assert!(sess.waiting());
        assert_eq!(sess.extra["future"], serde_json::json!({"x": 1}));
        assert_eq!(s.machine("mini-1").unwrap().capabilities, ["peek"]);
        assert!(s.machines[0].extra.contains_key("load"));
    }

    #[test]
    fn names_come_from_the_prompt() {
        assert_eq!(
            name_from_prompt("fix the  flaky test"),
            "fix the flaky test"
        );
        let long = "word ".repeat(30);
        assert!(name_from_prompt(&long).len() <= 40);
        assert_eq!(name_from_prompt(&"x".repeat(60)).len(), 40);
        assert_eq!(name_from_prompt("  "), "plugin session");
    }
}
