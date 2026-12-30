//! A real agent joined to a scratch fleet server, running a fake Claude Code (a shell script
//! given `FAKE_DIR`), for the tunnel and attach tests.

use std::path::PathBuf;
use std::time::Duration;

use pooltime::fleet::agent::{self, AgentConfig};
use pooltime::fleet::claude::ClaudeCli;
use pooltime::fleet::server::auth::{CodeTrust, Role, JOIN_TTL};
use pooltime::fleet::tls;
use serde_json::Value;

use crate::fleet_server::Fleet;

/// The server's certificate in a file, as an agent or view pins it.
pub async fn pinned_cert(f: &Fleet, dir: &tempfile::TempDir) -> PathBuf {
    let pem = tls::join_trust(&f.base, &f.fingerprint).await.unwrap();
    let path = dir.path().join("server.pem");
    std::fs::write(&path, pem).unwrap();
    path
}

/// A running agent; stopped when dropped. It runs on a runtime of its own, as in a process of
/// its own: stopping it ends every task it started (its attach streams too), as an agent
/// restart does.
pub struct Agent {
    running: Option<Running>,
    cfg: AgentConfig,
    cli: ClaudeCli,
    fake: tempfile::TempDir,
    _fleet_dir: tempfile::TempDir,
}

struct Running {
    stop: tokio::sync::oneshot::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

/// Run `agent::run` on a runtime of its own, in a thread; the runtime is shut down once it
/// returns.
fn launch(cfg: AgentConfig, cli: ClaudeCli) -> Running {
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let _ = agent::run(cfg, cli, async {
                let _ = rx.await;
            })
            .await;
        });
        rt.shutdown_timeout(Duration::from_secs(2));
    });
    Running { stop, thread }
}

impl Agent {
    /// The fake Claude Code's folder (`FAKE_DIR`), canonical.
    pub fn fake_dir(&self) -> PathBuf {
        self.fake.path().canonicalize().unwrap()
    }

    /// Its fleet folder (`agent.toml`, the pinned certificate, the SSH host key).
    pub fn fleet_dir(&self) -> &std::path::Path {
        self._fleet_dir.path()
    }

    /// Stop it as its process ending would: everything it runs ends, its websockets close.
    pub async fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.stop.send(());
            tokio::task::spawn_blocking(move || r.thread.join())
                .await
                .unwrap()
                .unwrap();
        }
    }

    /// Change its config for the next [`Agent::restart`].
    pub fn configure(&mut self, f: impl FnOnce(&mut AgentConfig)) {
        f(&mut self.cfg);
    }

    /// Start it again (stopped first), with the same fleet folder and config.
    pub async fn restart(&mut self) {
        self.stop().await;
        self.running = Some(launch(self.cfg.clone(), self.cli.clone()));
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(r) = self.running.take() {
            let _ = r.stop.send(());
        }
    }
}

/// Join an agent named `laptop` to `f` and run it with `script` as its Claude Code (run by
/// `sh`; `claude agents` should print `$FAKE_DIR/agents.json`, which holds `sessions`).
/// `tweak` changes its config before it starts.
pub async fn agent(
    f: &Fleet,
    script: &str,
    sessions: Value,
    tweak: impl FnOnce(&mut AgentConfig),
) -> Agent {
    agent_named(f, "laptop", script, sessions, tweak).await
}

/// [`agent`], joined as `name`.
pub async fn agent_named(
    f: &Fleet,
    name: &str,
    script: &str,
    sessions: Value,
    tweak: impl FnOnce(&mut AgentConfig),
) -> Agent {
    let (fake, fleet_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let p = fake.path();
    std::fs::write(p.join("claude.sh"), script).unwrap();
    std::fs::create_dir(p.join("config")).unwrap();
    std::fs::write(p.join("agents.json"), sessions.to_string()).unwrap();
    let code = f
        .auth
        .auth
        .create_join_code(
            Role::Machine,
            name,
            JOIN_TTL,
            &f.base,
            CodeTrust::Pinned(&f.fingerprint),
        )
        .unwrap();
    agent::join(fleet_dir.path(), &code).await.unwrap();
    let mut cfg = AgentConfig::load(fleet_dir.path()).unwrap();
    let argv = vec!["sh".into(), p.join("claude.sh").to_string_lossy().into()];
    cfg.claude = argv.clone();
    cfg.auto_update = false;
    cfg.cleanup.enabled = false;
    tweak(&mut cfg);
    let mut cli = ClaudeCli::new(argv);
    cli.config_dir = Some(p.join("config"));
    cli.env
        .insert("FAKE_DIR".into(), p.to_string_lossy().into());
    Agent {
        running: Some(launch(cfg.clone(), cli.clone())),
        cfg,
        cli,
        fake,
        _fleet_dir: fleet_dir,
    }
}
