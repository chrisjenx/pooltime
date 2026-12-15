//! The fleet agent: joins a server, reports this machine's Claude Code sessions and runs the
//! commands the server sends.

pub mod cleanup;
pub mod config;
pub mod files;
pub mod images;
pub mod inbox;
pub mod ledger;
pub mod profiles;
pub mod report;
pub mod resources;
pub mod runner;
pub mod share;
pub mod tail;
pub mod update;
pub mod watch;
pub mod worktrees;

use std::path::Path;

use anyhow::{bail, Context};
use serde_json::Value;

pub use config::AgentConfig;
pub use runner::run;

use super::join::redeem;
use super::tls;
use crate::fsutil::atomic_write;

const CERT_FILE: &str = "agent-server.pem";

/// Redeem a join code (over a connection pinned to the code's certificate fingerprint, or with
/// system trust for a `ptj2.` system-trust code) and store the result as `agent.toml` (keeping the settings of an earlier one, if any). When the server
/// hands out this machine's pool key, Claude Code here is pointed at the pool; returns the
/// settings file written then.
pub async fn join(
    fleet_dir: &Path,
    code: &str,
) -> anyhow::Result<(AgentConfig, Option<std::path::PathBuf>)> {
    let joined = redeem(code).await?;
    if joined.role != "machine" {
        bail!(
            "this join code is for a {}, not a machine (create one with `pooltime server add-machine`)",
            joined.role
        );
    }
    tls::create_private_dir(fleet_dir)?;
    let cert = fleet_dir.join(CERT_FILE);
    save_cert(&cert, joined.pem.as_deref())?;
    // Everything an earlier agent.toml set is kept; only the server identity is new.
    let cfg = match AgentConfig::load(fleet_dir) {
        Ok(old) => AgentConfig {
            server: joined.server,
            token: joined.token,
            machine: joined.name,
            cert,
            trust: joined.trust,
            ..old
        },
        Err(_) => AgentConfig {
            trust: joined.trust,
            ..AgentConfig::new(joined.server, joined.token, joined.name, cert)
        },
    };
    cfg.save(fleet_dir)?;
    let gateway = match &joined.inference {
        Some((url, key)) => {
            let dir =
                crate::fleet::claude::resolve_config_dir(cfg.claude_config_dir.as_deref(), |k| {
                    std::env::var(k).ok()
                });
            setup_claude_env(&dir, url, key)?;
            Some(dir.join("settings.json"))
        }
        None => None,
    };
    Ok((cfg, gateway))
}

/// Save the pinned certificate, or, under system trust, remove one left by an earlier join so
/// nothing can pin it by mistake.
pub(crate) fn save_cert(path: &Path, pem: Option<&str>) -> anyhow::Result<()> {
    match pem {
        Some(pem) => atomic_write(path, pem.as_bytes(), 0o600).context("write server certificate"),
        None => match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("remove {}", path.display()))
            }
            _ => Ok(()),
        },
    }
}

/// Write `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` into `env` in `config_dir/settings.json`,
/// leaving everything else as it is. Returns whether the file changed.
pub fn setup_claude_env(
    config_dir: &Path,
    base_url: &str,
    auth_token: &str,
) -> anyhow::Result<bool> {
    let path = config_dir.join("settings.json");
    std::fs::create_dir_all(config_dir)
        .with_context(|| format!("create {}", config_dir.display()))?;
    let mut bad_env = false;
    let outcome = crate::claude_code::patch_json_mode(&path, 0o600, |settings| {
        let env = settings
            .entry("env")
            .or_insert_with(|| Value::Object(Default::default()));
        let Value::Object(env) = env else {
            bad_env = true;
            return false;
        };
        let mut changed = false;
        for (k, v) in [
            ("ANTHROPIC_BASE_URL", base_url),
            ("ANTHROPIC_AUTH_TOKEN", auth_token),
        ] {
            if env.get(k).and_then(Value::as_str) != Some(v) {
                env.insert(k.into(), Value::String(v.into()));
                changed = true;
            }
        }
        changed
    })?;
    if bad_env {
        bail!("`env` in {} is not an object", path.display());
    }
    match outcome {
        crate::fsutil::WriteOutcome::Written => Ok(true),
        crate::fsutil::WriteOutcome::Unchanged => Ok(false),
        _ => bail!("{} kept changing; try again", path.display()),
    }
}

#[cfg(test)]
mod join_tests {
    use super::*;

    #[test]
    fn save_cert_writes_a_pin_and_removes_a_stale_one_under_system_trust() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join(CERT_FILE);
        save_cert(&p, Some("PEM")).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "PEM");
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        save_cert(&p, None).unwrap();
        assert!(!p.exists());
        save_cert(&p, None).unwrap();
    }
}
