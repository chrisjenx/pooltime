//! A fleet as the session source: the fleet's public HTTP API through the view client, like any
//! other view (the fleet server in this daemon, or the fleet this machine joined).

use anyhow::bail;
use async_trait::async_trait;
use pooltime_plugin::{Peek, PushResult, Repo, StartParams, StartResult};
use tokio::sync::watch;

use super::{name_from_prompt, no_transcript, repos_of, NotFound, Snap, Source, SourceState, Task};
use crate::fleet::proto::{capability, CommandResult};
use crate::fleet::view::client::{Client, NewSession};

pub struct FleetSource {
    client: Client,
    kind: &'static str,
    machine: Option<String>,
    rx: watch::Receiver<SourceState>,
    _follow: Task,
    /// Dropped with the source (the minted token's cleanup).
    _guard: Option<Box<dyn Send + Sync>>,
}

impl FleetSource {
    /// Keep `guard` until the source is dropped.
    pub fn with_guard(mut self, guard: impl Send + Sync + 'static) -> FleetSource {
        self._guard = Some(Box::new(guard));
        self
    }

    /// Follow the fleet behind `client`. `kind` is `fleet-server` or `view`; `machine` is this
    /// machine's name in the fleet when known.
    pub fn new(client: Client, kind: &'static str, machine: Option<String>) -> FleetSource {
        let (tx, rx) = watch::channel(SourceState::Starting);
        let follower = client.clone();
        let task = tokio::spawn(async move {
            follower
                .follow(|snap| {
                    let state = match snap {
                        Some(s) => SourceState::Up(std::sync::Arc::new(Snap::from_fleet(&s))),
                        None => SourceState::Down("the fleet's event stream is down".into()),
                    };
                    tx.send_if_modified(|cur| {
                        let changed = *cur != state;
                        *cur = state;
                        changed
                    });
                })
                .await
        });
        FleetSource {
            client,
            kind,
            machine,
            rx,
            _follow: Task(task),
            _guard: None,
        }
    }

    fn latest(&self) -> Option<std::sync::Arc<Snap>> {
        match &*self.rx.borrow() {
            SourceState::Up(s) => Some(s.clone()),
            _ => None,
        }
    }
}

/// The machine of an agent's answer, or its error.
fn done((machine, r): (String, CommandResult)) -> anyhow::Result<String> {
    if r.ok {
        Ok(machine)
    } else {
        bail!(r.error.unwrap_or_else(|| format!("{machine} refused")))
    }
}

/// Whether an error says the agent's version lacks the command (the server's 409).
fn unsupported(e: &anyhow::Error) -> bool {
    format!("{e:#}").contains("does not support")
}

#[async_trait]
impl Source for FleetSource {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn machine(&self) -> Option<String> {
        self.machine.clone()
    }

    fn subscribe(&self) -> watch::Receiver<SourceState> {
        self.rx.clone()
    }

    async fn snapshot(&self) -> anyhow::Result<Snap> {
        Ok(Snap::from_fleet(&self.client.snapshot().await?))
    }

    async fn peek(&self, session_id: &str, tools: Option<u32>) -> anyhow::Result<Peek> {
        let snap = match self.latest() {
            Some(s) => s,
            None => std::sync::Arc::new(self.snapshot().await?),
        };
        let Some(s) = snap.session(session_id) else {
            return Err(NotFound(format!("no session {session_id}")).into());
        };
        let can_peek = snap
            .machine(&s.machine)
            .is_some_and(|m| m.capabilities.iter().any(|c| c == capability::PEEK));
        if !can_peek {
            return Ok(no_transcript(session_id, &s.machine));
        }
        match self.client.peek(session_id, tools).await {
            Ok((_, mut p)) => {
                p.session_id = session_id.to_owned();
                Ok(p)
            }
            Err(e) if unsupported(&e) => Ok(no_transcript(session_id, &s.machine)),
            Err(e) => Err(e),
        }
    }

    async fn reply(&self, session_id: &str, text: &str) -> anyhow::Result<String> {
        done(self.client.reply(session_id, text, &[], None).await?)
    }

    async fn stop(&self, session_id: &str) -> anyhow::Result<String> {
        done(self.client.session_action(session_id, "stop").await?)
    }

    async fn remove(&self, session_id: &str) -> anyhow::Result<String> {
        done(self.client.session_action(session_id, "remove").await?)
    }

    async fn pin(&self, session_id: &str, pinned: bool) -> anyhow::Result<String> {
        done(self.client.pin(session_id, pinned).await?)
    }

    async fn rename(&self, session_id: &str, name: &str) -> anyhow::Result<String> {
        done(self.client.rename(session_id, name).await?)
    }

    async fn start(&self, p: &StartParams) -> anyhow::Result<StartResult> {
        let name = p
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| name_from_prompt(&p.prompt));
        let new = NewSession {
            repo: &p.repo,
            subdir: None,
            name: &name,
            prompt: &p.prompt,
            machine: p.machine.as_deref().filter(|m| !m.is_empty()),
            attach: false,
            images: &[],
            client_ref: None,
            profile: None,
        };
        let (machine, r) = self
            .client
            .dispatch_with_model(&new, p.model.as_deref().filter(|m| !m.is_empty()))
            .await?;
        if !r.ok {
            bail!(r.error.unwrap_or_else(|| format!("{machine} refused")));
        }
        Ok(StartResult {
            machine,
            session_id: r.session_id,
            job_id: r.job_id,
        })
    }

    async fn read_file(&self, machine: &str, path: &str) -> anyhow::Result<Vec<u8>> {
        Ok(self.client.file(machine, path, None).await?.0.to_vec())
    }

    async fn repos(&self) -> anyhow::Result<Vec<Repo>> {
        let snap = match self.latest() {
            Some(s) => s,
            None => std::sync::Arc::new(self.snapshot().await?),
        };
        Ok(repos_of(&snap))
    }

    async fn push(&self) -> anyhow::Result<PushResult> {
        let p = self.client.push_config().await?;
        Ok(PushResult {
            enabled: p.enabled,
            events: p.events,
            devices: p.devices as u64,
        })
    }
}
