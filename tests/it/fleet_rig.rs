//! A real agent joined to a scratch fleet server, running a fake Claude Code (a shell script
//! given `FAKE_DIR`), for the tunnel and attach tests.

use std::path::PathBuf;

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

/// A running agent; stopped when dropped.
pub struct Agent {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    fake: tempfile::TempDir,
    _fleet_dir: tempfile::TempDir,
}

impl Agent {
    /// The fake Claude Code's folder (`FAKE_DIR`), canonical.
    pub fn fake_dir(&self) -> PathBuf {
        self.fake.path().canonicalize().unwrap()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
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
            "laptop",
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
    let (stop, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = agent::run(cfg, cli, async {
            let _ = rx.await;
        })
        .await;
    });
    Agent {
        stop: Some(stop),
        fake,
        _fleet_dir: fleet_dir,
    }
}
