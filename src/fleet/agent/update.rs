//! The agent keeps itself on the latest pooltime: `pooltime update --yes` (Homebrew or the install
//! script, moving a local pool service too), then a restart onto the new binary. Restarting is
//! safe at any time: sessions belong to Claude Code's supervisor, not to the agent.

use std::os::unix::process::CommandExt;
use std::time::Duration;

use anyhow::Context;

use crate::cli::update::{installed_bin, latest_release_tag, this_install, Method};
use crate::version::Version;

/// The first release with fleet mode: an older release (a hotfix of an earlier line) would replace
/// the agent with a binary that has no `agent` command.
const FIRST_FLEET_RELEASE: &str = "1.5.0";
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// Check now and then forever; returns only when updates are off.
pub async fn update_loop(enabled: bool) {
    if !enabled {
        return std::future::pending().await;
    }
    tokio::time::sleep(FIRST_CHECK).await;
    loop {
        if let Err(e) = check_once().await {
            tracing::warn!("update check failed: {e:#}");
        }
        tokio::time::sleep(CHECK_EVERY).await;
    }
}

/// Whether a binary installed with `method` at `current` should move to `latest`.
fn wanted(method: &Method, current: &Version, latest: &Version) -> bool {
    let floor = Version::parse(FIRST_FLEET_RELEASE).expect("valid");
    matches!(method, Method::Homebrew { .. } | Method::Script { .. })
        && latest > current
        && *latest >= floor
}

/// The latest release when this binary can and should move to it (views say so; agents install it).
pub async fn newer_release() -> anyhow::Result<Option<Version>> {
    let (_, method) = this_install()?;
    let current = Version::parse(env!("CARGO_PKG_VERSION")).context("own version")?;
    let latest = Version::parse(&latest_release_tag().await?);
    Ok(latest.filter(|l| wanted(&method, &current, l)))
}

async fn check_once() -> anyhow::Result<()> {
    let Some(latest) = newer_release().await? else {
        return Ok(());
    };
    let (exe, method) = this_install()?;
    tracing::info!(%latest, "updating pooltime");
    let out = tokio::process::Command::new(&exe)
        .args(["update", "--yes"])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .context("run pooltime update")?;
    if !out.status.success() {
        anyhow::bail!(
            "pooltime update failed: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        );
    }
    let bin = installed_bin(&method, &exe);
    let err = std::process::Command::new(&bin)
        .args(std::env::args_os().skip(1))
        .exec();
    Err(err).with_context(|| format!("restart onto {}", bin.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn only_release_installs_move_and_only_to_a_newer_fleet_release() {
        let script = Method::Script { dir: "/x".into() };
        assert!(wanted(&script, &v("1.5.0"), &v("1.5.1")));
        assert!(wanted(
            &Method::Homebrew { brew: "/b".into() },
            &v("1.5.0"),
            &v("1.6.0")
        ));
        assert!(!wanted(&script, &v("1.5.1"), &v("1.5.1")));
        assert!(!wanted(&script, &v("1.4.0"), &v("1.4.1")));
        assert!(!wanted(&Method::Dev, &v("1.5.0"), &v("1.6.0")));
        assert!(!wanted(&Method::Cargo, &v("1.5.0"), &v("1.6.0")));
    }
}
