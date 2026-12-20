//! This machine's Claude Code as the session source, without a fleet: `claude agents` polled
//! every two seconds through the agent's Claude Code adapter.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::bail;
use async_trait::async_trait;
use pooltime_plugin::{Machine, Peek, Repo, StartParams, StartResult};
use tokio::sync::watch;

use super::{name_from_prompt, Invalid, NotFound, Snap, Source, SourceState, Task};
use crate::fleet::claude::ClaudeCli;
use crate::fleet::proto::{capability, FleetSession};

pub const POLL: Duration = Duration::from_secs(2);

/// What a local source runs and offers.
#[derive(Clone, Debug)]
pub struct LocalSetup {
    pub cli: ClaudeCli,
    /// The name sessions and the machine carry.
    pub machine: String,
    pub host: String,
    /// Repo name to directory.
    pub repos: BTreeMap<String, String>,
    /// Folders `read_file` may read from (the repos and temp folders).
    pub file_roots: Vec<PathBuf>,
    pub poll: Duration,
}

impl LocalSetup {
    /// This machine: `fleet/agent.toml` when it has one (its Claude Code command, repos, file
    /// rules and machine name), else `claude` on `PATH`, no repos, and the short host name.
    pub fn detect(fleet_dir: &Path) -> LocalSetup {
        let host = short_hostname();
        match crate::fleet::agent::config::AgentConfig::load(fleet_dir) {
            Ok(cfg) => LocalSetup {
                cli: cfg.claude_cli(),
                machine: cfg.machine.clone(),
                host,
                repos: cfg.all_repos(),
                file_roots: crate::fleet::agent::files::roots(&cfg),
                poll: POLL,
            },
            Err(_) => LocalSetup {
                cli: ClaudeCli::new(vec!["claude".into()]),
                machine: host.clone(),
                host,
                repos: BTreeMap::new(),
                file_roots: vec![std::env::temp_dir(), PathBuf::from("/tmp")],
                poll: POLL,
            },
        }
    }
}

/// The host name up to its first dot, or `local`.
pub fn short_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname NUL-terminates within it or fails.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    let name = if rc == 0 {
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    } else {
        String::new()
    };
    short(&name)
}

fn short(name: &str) -> String {
    let s = name.split('.').next().unwrap_or("").trim();
    if s.is_empty() {
        "local".into()
    } else {
        s.to_owned()
    }
}

pub struct LocalSource {
    setup: LocalSetup,
    rx: watch::Receiver<SourceState>,
    _poll: Task,
}

/// What this machine can do for plugins.
const CAPABILITIES: &[&str] = &[
    capability::DISPATCH,
    capability::STOP,
    capability::REMOVE,
    capability::PIN,
    capability::RENAME,
    capability::REPLY,
    capability::FILES,
    capability::PEEK,
];

impl LocalSource {
    pub fn new(setup: LocalSetup) -> LocalSource {
        let (tx, rx) = watch::channel(SourceState::Starting);
        let s = setup.clone();
        let task = tokio::spawn(async move {
            loop {
                let state = match list(&s).await {
                    Ok(snap) => SourceState::Up(Arc::new(snap)),
                    Err(e) => SourceState::Down(format!("{e:#}")),
                };
                tx.send_if_modified(|cur| {
                    let changed = *cur != state;
                    *cur = state;
                    changed
                });
                tokio::time::sleep(s.poll).await;
            }
        });
        LocalSource {
            setup,
            rx,
            _poll: Task(task),
        }
    }

    /// Fail with `NOT_FOUND` for a session the last listing does not have.
    fn known(&self, session_id: &str) -> anyhow::Result<()> {
        if let SourceState::Up(s) = &*self.rx.borrow() {
            if s.session(session_id).is_none() {
                return Err(NotFound(format!("no session {session_id} on this machine")).into());
            }
        }
        Ok(())
    }

    fn mine(&self, machine: &str) -> anyhow::Result<()> {
        if machine.is_empty() || machine == self.setup.machine || machine == "local" {
            Ok(())
        } else {
            Err(NotFound(format!(
                "no machine {machine}: this host runs without a fleet (only {})",
                self.setup.machine
            ))
            .into())
        }
    }

    /// The directory of `repo`: the name or path of a configured repo (`fleet/agent.toml`, as
    /// the fleet agent allows), or the folder a session on this machine already runs in. Never
    /// any other directory: a plugin may not start Claude Code wherever it likes.
    fn repo_dir(&self, repo: &str) -> anyhow::Result<PathBuf> {
        if let Some(p) = self.setup.repos.get(repo) {
            return Ok(crate::fleet::agent::config::expand_home(p));
        }
        let same = |a: &Path, b: &Path| {
            a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
        };
        let wanted = Path::new(repo);
        if wanted.is_absolute() {
            let configured = self
                .setup
                .repos
                .values()
                .map(|p| crate::fleet::agent::config::expand_home(p))
                .find(|p| same(p, wanted));
            if let Some(p) = configured {
                return Ok(p);
            }
            if let SourceState::Up(s) = &*self.rx.borrow() {
                let in_use = s
                    .sessions
                    .iter()
                    .any(|x| !x.project_dir.is_empty() && same(Path::new(&x.project_dir), wanted));
                if in_use && wanted.is_dir() {
                    return Ok(wanted.to_path_buf());
                }
            }
        }
        Err(Invalid(format!(
            "unknown repo {repo:?}: name one from repos.list (configure repos with `pooltime agent \
             set --repo`) or a folder a session on this machine runs in"
        ))
        .into())
    }
}

fn machine_of(setup: &LocalSetup) -> Machine {
    Machine {
        name: setup.machine.clone(),
        host: setup.host.clone(),
        online: true,
        repos: setup
            .repos
            .iter()
            .map(|(name, path)| Repo {
                machine: None,
                name: name.clone(),
                path: path.clone(),
                project: None,
            })
            .collect(),
        capabilities: CAPABILITIES.iter().map(|c| c.to_string()).collect(),
        pooltime_version: Some(env!("CARGO_PKG_VERSION").into()),
        ..Machine::default()
    }
}

async fn list(setup: &LocalSetup) -> anyhow::Result<Snap> {
    let rows = setup.cli.list().await?;
    Ok(Snap {
        sessions: rows
            .into_iter()
            .filter_map(|info| {
                super::convert(&FleetSession {
                    machine: setup.machine.clone(),
                    info,
                    offline_since: None,
                    placement: None,
                })
            })
            .collect(),
        machines: vec![machine_of(setup)],
    })
}

#[async_trait]
impl Source for LocalSource {
    fn kind(&self) -> &'static str {
        "local"
    }

    fn machine(&self) -> Option<String> {
        Some(self.setup.machine.clone())
    }

    fn subscribe(&self) -> watch::Receiver<SourceState> {
        self.rx.clone()
    }

    async fn snapshot(&self) -> anyhow::Result<Snap> {
        list(&self.setup).await
    }

    async fn peek(&self, session_id: &str, tools: Option<u32>) -> anyhow::Result<Peek> {
        self.known(session_id)?;
        let tools = tools.map_or(crate::fleet::claude::peek::DEFAULT_TOOLS, |t| t as usize);
        let mut p = self.setup.cli.peek(session_id, tools).await?;
        p.session_id = session_id.to_owned();
        p.machine = self.setup.machine.clone();
        Ok(p)
    }

    async fn reply(&self, session_id: &str, text: &str) -> anyhow::Result<String> {
        self.known(session_id)?;
        self.setup.cli.reply_session(session_id, text).await?;
        Ok(self.setup.machine.clone())
    }

    async fn stop(&self, session_id: &str) -> anyhow::Result<String> {
        self.known(session_id)?;
        self.setup.cli.stop_session(session_id).await?;
        Ok(self.setup.machine.clone())
    }

    async fn remove(&self, session_id: &str) -> anyhow::Result<String> {
        self.known(session_id)?;
        self.setup.cli.remove_session(session_id).await?;
        Ok(self.setup.machine.clone())
    }

    async fn pin(&self, session_id: &str, pinned: bool) -> anyhow::Result<String> {
        self.known(session_id)?;
        self.setup.cli.pin_session(session_id, pinned).await?;
        Ok(self.setup.machine.clone())
    }

    async fn rename(&self, session_id: &str, name: &str) -> anyhow::Result<String> {
        self.known(session_id)?;
        self.setup.cli.rename_session(session_id, name).await?;
        Ok(self.setup.machine.clone())
    }

    async fn start(&self, p: &StartParams) -> anyhow::Result<StartResult> {
        if let Some(m) = &p.machine {
            self.mine(m)?;
        }
        if p.prompt.trim().is_empty() {
            bail!(Invalid("a prompt cannot be empty".into()));
        }
        let dir = self.repo_dir(&p.repo)?;
        let name = p
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| name_from_prompt(&p.prompt));
        let d = self
            .setup
            .cli
            .dispatch_with_model(&dir, &name, &p.prompt, p.model.as_deref(), None)
            .await?;
        Ok(StartResult {
            machine: self.setup.machine.clone(),
            session_id: Some(d.session_id),
            job_id: Some(d.job_id),
        })
    }

    async fn read_file(&self, machine: &str, path: &str) -> anyhow::Result<Vec<u8>> {
        self.mine(machine)?;
        let roots = self.setup.file_roots.clone();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || crate::fleet::agent::files::read(&roots, &path))
            .await?
            .map_err(anyhow::Error::msg)
    }

    async fn repos(&self) -> anyhow::Result<Vec<Repo>> {
        Ok(machine_of(&self.setup)
            .repos
            .into_iter()
            .map(|r| Repo {
                machine: Some(self.setup.machine.clone()),
                ..r
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `claude` answering `agents --json --all` with one blocked session.
    fn fake_claude(dir: &Path) -> ClaudeCli {
        let script = dir.join("claude");
        let agents = r#"[{"id":"job1","sessionId":"s1","name":"fix tests","cwd":"/tmp","state":"blocked","status":"waiting","needs":"pick one"}]"#;
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nif [ \"$1\" = agents ]; then echo '{agents}'; exit 0; fi\n\
                 echo \"$@\" >> \"{}\"\n",
                dir.join("calls").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cli = ClaudeCli::new(vec![script.to_string_lossy().into_owned()]);
        cli.config_dir = Some(dir.join("cfg"));
        cli
    }

    fn setup(dir: &Path) -> LocalSetup {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("shot.png"), b"png").unwrap();
        std::fs::write(dir.join("secret"), b"no").unwrap();
        LocalSetup {
            cli: fake_claude(dir),
            machine: "mini-1".into(),
            host: "mini-1".into(),
            repos: BTreeMap::from([("app".into(), repo.to_string_lossy().into_owned())]),
            file_roots: vec![repo],
            poll: Duration::from_millis(50),
        }
    }

    #[tokio::test]
    async fn lists_this_machine_and_follows_it() {
        let d = tempfile::tempdir().unwrap();
        let src = LocalSource::new(setup(d.path()));
        let mut rx = src.subscribe();
        let snap = loop {
            if let SourceState::Up(s) = &*rx.borrow_and_update() {
                break s.clone();
            }
            rx.changed().await.unwrap();
        };
        assert_eq!(snap.machines.len(), 1);
        assert_eq!(snap.machines[0].name, "mini-1");
        assert!(snap.machines[0].capabilities.contains(&"peek".to_string()));
        let s = snap.session("s1").expect("the fake session");
        assert_eq!(s.machine, "mini-1");
        assert_eq!(src.kind(), "local");
        let repos = src.repos().await.unwrap();
        assert_eq!(repos[0].name, "app");
        assert_eq!(repos[0].machine.as_deref(), Some("mini-1"));
        // Unknown sessions are NOT_FOUND before anything runs.
        let e = src.stop("nope").await.unwrap_err();
        assert!(e.downcast_ref::<NotFound>().is_some(), "{e:#}");
        src.stop("s1").await.unwrap();
        let calls = std::fs::read_to_string(d.path().join("calls")).unwrap();
        assert!(calls.contains("stop job1"), "{calls}");
    }

    #[tokio::test]
    async fn files_only_from_the_shared_folders_of_this_machine() {
        let d = tempfile::tempdir().unwrap();
        let src = LocalSource::new(setup(d.path()));
        let shot = d.path().join("repo/shot.png");
        assert_eq!(
            src.read_file("mini-1", &shot.to_string_lossy())
                .await
                .unwrap(),
            b"png"
        );
        assert!(src
            .read_file("mini-1", &d.path().join("secret").to_string_lossy())
            .await
            .is_err());
        let e = src
            .read_file("mini-2", &shot.to_string_lossy())
            .await
            .unwrap_err();
        assert!(e.downcast_ref::<NotFound>().is_some());
    }

    #[tokio::test]
    async fn start_takes_only_configured_repos_or_a_sessions_folder() {
        let d = tempfile::tempdir().unwrap();
        let src = LocalSource::new(setup(d.path()));
        assert!(src.repo_dir("app").unwrap().ends_with("repo"));
        let repo = d.path().join("repo");
        assert_eq!(src.repo_dir(&repo.to_string_lossy()).unwrap(), repo);
        // Any other directory is refused, however real.
        let other = d.path().to_string_lossy().into_owned();
        for bad in [
            "nope",
            "relative/dir",
            "/does/not/exist",
            "/",
            other.as_str(),
        ] {
            let e = src.repo_dir(bad).unwrap_err();
            assert!(e.downcast_ref::<Invalid>().is_some(), "{bad}");
        }
        // The folder a session already runs in is allowed (the fake lists one in /tmp).
        until_up(&src).await;
        let tmp = std::fs::canonicalize("/tmp").unwrap();
        assert!(src.repo_dir(&tmp.to_string_lossy()).is_ok());
        let p = StartParams {
            prompt: "hi".into(),
            repo: "app".into(),
            machine: Some("elsewhere".into()),
            ..StartParams::default()
        };
        assert!(src.start(&p).await.is_err());
    }

    async fn until_up(src: &LocalSource) {
        for _ in 0..200 {
            if matches!(&*src.rx.borrow(), SourceState::Up(_)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the local source never listed");
    }

    #[test]
    fn short_names() {
        assert_eq!(short("mini-1.local"), "mini-1");
        assert_eq!(short(""), "local");
        assert!(!short_hostname().contains('.'));
    }
}
