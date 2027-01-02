//! The fleet agent: joins a server, reports this machine's Claude Code sessions and runs the
//! commands the server sends.

pub mod adopt;
pub mod checks;
pub mod cleanup;
pub mod clone;
pub mod colors;
pub mod config;
pub mod credentials;
pub mod dialogs;
pub mod doctor;
pub mod files;
pub mod guard_rules;
pub mod images;
pub mod inbox;
pub mod inference;
pub mod instance;
pub mod launched;
pub mod ledger;
pub mod mcp;
pub mod mcp_login;
pub mod mcp_relay;
pub mod mcp_status;
pub mod model_run;
pub mod moves;
pub mod own_worktree;
pub mod peer_settings;
pub mod peers;
pub mod plans;
pub mod profiles;
pub mod prompts;
pub mod reads;
pub mod rename;
pub mod replies;
pub mod report;
pub mod resources;
pub mod resume;
pub mod runner;
pub mod same_user;
pub mod secrets_login;
mod setup;
pub mod share;
pub mod shell_waits;
pub mod stuck;
pub mod sync;
pub mod tail;
pub mod trust;
pub mod update;
pub mod uploads;
pub mod usage;
pub mod watch;
pub mod words;
pub mod worktrees;

use std::path::Path;

use anyhow::{bail, Context};
use serde_json::Value;

pub use config::AgentConfig;
pub use runner::{run, run_launched, Ended};

use super::join::redeem;
use super::tls;
use crate::fsutil::atomic_write;

const CERT_FILE: &str = "agent-server.pem";

/// Redeem a join code (over a connection pinned to the code's certificate fingerprint, or with
/// system trust for a `ptj2.` system-trust code) and store the result as `agent.toml` (keeping
/// the settings of an earlier one, if any). When the server hands out this machine's pool key,
/// returns it (URL and key) to give to [`point_at_pool`] once the profiles are settled, so it
/// lands in the default profile actually served.
/// Refuses a join `code` for another fleet server than the one agent.toml in `fleet_dir`
/// already names, unless `force`: rejoining elsewhere sends this machine's logins (the
/// Bitwarden one, its sign-ins) to that server, so it is never done by the way. An agent.toml
/// that is there but can't be read is refused the same way. A code that doesn't decode is left
/// for the join itself to refuse.
pub fn check_join_server(fleet_dir: &Path, code: &str, force: bool) -> anyhow::Result<()> {
    let Ok(jc) = crate::fleet::server::auth::JoinCode::decode(code) else {
        return Ok(());
    };
    if force {
        return Ok(());
    }
    // Fails closed: an agent.toml that is there but can't be read (or is refused, a link) may
    // name another server just the same.
    let old = match AgentConfig::load(fleet_dir) {
        Ok(old) => old,
        // Only a file that isn't there lets the join through; anything else (no permission to
        // look, say) is refused like a file that can't be read.
        Err(_)
            if AgentConfig::path(fleet_dir)
                .symlink_metadata()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(())
        }
        Err(e) => bail!(
            "{:#}\nthis machine may already be in another fleet: to join this one anyway, run \
             pooltime agent join --force",
            e
        ),
    };
    let norm = |u: &str| u.trim().trim_end_matches('/').to_ascii_lowercase();
    if norm(&old.server) == norm(&jc.url) {
        return Ok(());
    }
    bail!(
        "this machine is already in the fleet of {}, and this code is for {}: to move it to the \
         other fleet (which then gets its logins), run pooltime agent join --force",
        old.server,
        jc.url
    )
}

pub async fn join(
    fleet_dir: &Path,
    code: &str,
) -> anyhow::Result<(AgentConfig, Option<(String, String)>)> {
    join_within(fleet_dir, code, config::LOCK_WAIT).await
}

/// [`join`], waiting `lock_wait` at most for another command that changes `agent.toml`. The lock is taken before
/// the code is redeemed and held to the end: redeeming revokes this machine's old token and spends the code, so
/// a busy lock must fail before that, not after, which would leave the machine with neither token.
#[doc(hidden)]
pub async fn join_within(
    fleet_dir: &Path,
    code: &str,
    lock_wait: std::time::Duration,
) -> anyhow::Result<(AgentConfig, Option<(String, String)>)> {
    tls::create_private_dir(fleet_dir)?;
    let lock = AgentConfig::lock_within(fleet_dir, lock_wait)?
        .context("the folder of agent.toml is not there")?;
    let joined = redeem(code).await?;
    if joined.role != "machine" {
        bail!(
            "this join code is for a {}, not a machine (create one with `pooltime server add-machine`)",
            joined.role
        );
    }
    let cert = fleet_dir.join(CERT_FILE);
    super::route::forget(&cert);
    save_cert(&cert, joined.pem.as_deref())?;
    let cfg = AgentConfig::update_or_new_held(fleet_dir, &lock, |old| {
        Ok(joined_config(old, &joined, cert))
    })?;
    Ok((cfg, joined.inference))
}

/// Point Claude Code at the pool (`url`, `key`) in the agent's default profile only (the first
/// it serves; `env_dir` is the environment's `CLAUDE_CONFIG_DIR`, for an agent serving one);
/// the others are never written. Returns the settings file.
pub fn point_at_pool(
    cfg: &AgentConfig,
    env_dir: Option<std::path::PathBuf>,
    url: &str,
    key: &str,
) -> anyhow::Result<std::path::PathBuf> {
    let dir = cfg
        .profile_dirs(env_dir)
        .into_iter()
        .next()
        .context("no Claude Code profile to point at the pool")?;
    setup_claude_env(&dir, url, key)?;
    Ok(dir.join("settings.json"))
}

/// The `agent.toml` a join leaves: everything an earlier one (`old`) set is kept, the server
/// identity is new, and the pool's inference URL, when the server hands one out, is recorded as
/// `gateway_url` (so a profile using it counts as pooled).
fn joined_config(
    old: Option<AgentConfig>,
    joined: &super::join::Joined,
    cert: std::path::PathBuf,
) -> AgentConfig {
    let (server, token, machine) = (
        joined.server.clone(),
        joined.token.clone(),
        joined.name.clone(),
    );
    let mut cfg = match old {
        Some(old) => AgentConfig {
            // It says something of the server it was set for.
            alone: old.alone && old.server == server,
            server,
            token,
            machine,
            cert,
            trust: joined.trust,
            ..old
        },
        None => AgentConfig {
            trust: joined.trust,
            ..AgentConfig::new(server, token, machine, cert)
        },
    };
    if let Some((url, _)) = &joined.inference {
        cfg.gateway_url = Some(url.clone());
    }
    cfg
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
    let busy = crate::fsutil::Busy::WRITE;
    let outcome = crate::claude_code::patch_json_mode(&path, 0o600, busy, |settings| {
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
    fn a_join_code_for_another_server_needs_force() {
        use crate::fleet::server::auth::JoinCode;
        let d = tempfile::tempdir().unwrap();
        let code = |url: &str| {
            JoinCode {
                url: url.into(),
                fingerprint: "ab".repeat(32),
                code: "FAKE-CODE".into(),
                trust: None,
            }
            .encode()
        };
        // Not joined yet: any server.
        check_join_server(d.path(), &code("https://a.example.com"), false).unwrap();
        AgentConfig::new(
            "https://a.example.com/".into(),
            "t".into(),
            "m".into(),
            "/c".into(),
        )
        .save(d.path())
        .unwrap();
        check_join_server(d.path(), &code("https://A.example.com"), false).unwrap();
        let e = check_join_server(d.path(), &code("https://b.example.com"), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("--force") && e.contains("b.example.com"), "{e}");
        assert!(!e.contains("FAKE"), "{e}");
        check_join_server(d.path(), &code("https://b.example.com"), true).unwrap();
        // An agent.toml that can't be read, or is refused (a link): refused unless --force.
        let toml = AgentConfig::path(d.path());
        std::fs::write(&toml, "not = [toml").unwrap();
        let e = check_join_server(d.path(), &code("https://a.example.com"), false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("--force"), "{e}");
        check_join_server(d.path(), &code("https://a.example.com"), true).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        AgentConfig::new(
            "https://a.example.com".into(),
            "t".into(),
            "m".into(),
            "/c".into(),
        )
        .save(elsewhere.path())
        .unwrap();
        std::fs::remove_file(&toml).unwrap();
        std::os::unix::fs::symlink(AgentConfig::path(elsewhere.path()), &toml).unwrap();
        assert!(check_join_server(d.path(), &code("https://a.example.com"), false).is_err());
    }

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

    fn joined(inference: Option<(&str, &str)>) -> super::super::join::Joined {
        super::super::join::Joined {
            server: "https://fleet.example.test".into(),
            trust: Default::default(),
            pem: None,
            token: "tok".into(),
            role: "machine".into(),
            name: "mini".into(),
            inference: inference.map(|(u, k)| (u.into(), k.into())),
        }
    }

    #[test]
    fn join_from_work_env_picking_personal_writes_only_personal() {
        let home = tempfile::tempdir().unwrap();
        let (personal, work) = (home.path().join(".claude-p"), home.path().join(".claude-w"));
        for d in [&personal, &work] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("settings.json"), "{}").unwrap();
        }
        let url = "https://fleet.example.test/inference";
        let mut cfg = joined_config(
            None,
            &joined(Some((url, "k"))),
            home.path().join("fleet/agent-server.pem"),
        );
        // Started where direnv picked the work profile; personal picked first.
        cfg.claude_profiles = vec![
            personal.to_string_lossy().into_owned(),
            work.to_string_lossy().into_owned(),
        ];
        let written = point_at_pool(&cfg, Some(work.clone()), url, "k").unwrap();
        assert_eq!(written, personal.join("settings.json"));
        let p = std::fs::read_to_string(personal.join("settings.json")).unwrap();
        assert!(p.contains(url));
        assert_eq!(
            std::fs::read_to_string(work.join("settings.json")).unwrap(),
            "{}"
        );
        // Serving one profile (none picked): the environment's, as before.
        cfg.claude_profiles.clear();
        std::fs::write(personal.join("settings.json"), "{}").unwrap();
        let written = point_at_pool(&cfg, Some(work.clone()), url, "k").unwrap();
        assert_eq!(written, work.join("settings.json"));
        assert_eq!(
            std::fs::read_to_string(personal.join("settings.json")).unwrap(),
            "{}"
        );
    }

    #[test]
    fn join_records_gateway_url() {
        let cert = std::path::PathBuf::from("/f/agent-server.pem");
        let url = "https://fleet.example.test/inference";
        let c = joined_config(None, &joined(Some((url, "key"))), cert.clone());
        assert_eq!(c.gateway_url.as_deref(), Some(url));
        assert_eq!((c.machine.as_str(), c.token.as_str()), ("mini", "tok"));
        assert!(!format!("{c:?}").contains("key"));
        // A rejoin keeps the earlier settings (profiles too) and takes the new gateway.
        let mut old = c.clone();
        old.claude_profiles = vec!["~/.claude-a".into()];
        let c = joined_config(
            Some(old.clone()),
            &joined(Some(("https://other.example.test/v1", "k"))),
            cert.clone(),
        );
        assert_eq!(
            c.gateway_url.as_deref(),
            Some("https://other.example.test/v1")
        );
        assert_eq!(c.claude_profiles, old.claude_profiles);
        // No pool handed out this time: the recorded one stays.
        let c = joined_config(Some(old), &joined(None), cert);
        assert_eq!(c.gateway_url.as_deref(), Some(url));
    }
}
