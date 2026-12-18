//! `pooltime server self-update`: the fleet server's host (a pool and fleet server installed
//! from a release tarball) moves itself to the newest release. Off by default: it runs only when
//! asked, or from the timer `--timer on` installs (a systemd user timer, or a launchd job on
//! macOS, every 6 hours).
//!
//! Careful, because the pool must never be left down:
//! 1. the release tarball is checked against `SHA256SUMS` and the new binary must run and name
//!    the release (`--version`) before it replaces the old one, which is kept as
//!    `pooltime.previous` ([`crate::release`]);
//! 2. the pool service moves onto it without closing its port (the supervisor re-executes in
//!    place, as `pooltime update` does); if that fails the pool keeps serving the old version and
//!    the old binary is put back;
//! 3. then the fleet server's service restarts (the server inside a pool moved with the pool).
//!
//! Only a binary this user can write is replaced: anything else (root-owned, Homebrew, a build
//! from source) is reported, and `sudo` is never run.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::cli::update::{Method, FORMULA};
use crate::config::Paths;
use crate::version::Version;

/// The last attempt, in the fleet dir.
pub const STATE_FILE: &str = "self-update.json";
/// The timer's launchd label / systemd unit name.
pub const TIMER_LABEL: &str = "dev.pooltime.self-update";
pub const TIMER_UNIT: &str = "pooltime-self-update";
/// How often the timer runs it.
pub const TIMER_EVERY_SECS: u64 = 6 * 60 * 60;

/// What the last self-update did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Attempt {
    pub at_ms: u64,
    pub from: String,
    pub to: String,
    /// `updated`, or why not.
    pub result: String,
    pub ok: bool,
}

/// What happened to the fleet server's service.
#[derive(Debug, PartialEq, Eq)]
pub enum ServerRestart {
    /// Restarted onto the new binary.
    Restarted,
    /// No fleet server service is installed (it may run inside the pool, which moved already).
    NotInstalled,
}

/// Everything a self-update does outside its own logic.
#[async_trait]
pub trait SelfSys: Send + Sync {
    async fn latest(&self) -> anyhow::Result<Version>;
    /// Download, check and install `version` into `dir` (the old binary kept).
    async fn install(&self, dir: &Path, version: &Version) -> anyhow::Result<()>;
    /// Put the kept binary back in `dir`.
    fn rollback(&self, dir: &Path) -> anyhow::Result<()>;
    /// Move a running pool service onto the binary just installed in `dir` without closing its
    /// port. `Ok(false)`: no pool service runs.
    async fn move_pool(&self, dir: &Path) -> anyhow::Result<bool>;
    fn restart_server(&self) -> anyhow::Result<ServerRestart>;
    fn save(&self, attempt: &Attempt);
    async fn confirm(&self, question: &str) -> anyhow::Result<bool>;
}

#[derive(Clone, Debug)]
pub struct Ctx {
    pub current: Version,
    pub method: Method,
    pub tty: bool,
    pub now_ms: u64,
}

/// `pooltime server self-update [--check] [--yes]`; returns the exit code.
pub async fn self_update(
    sys: &dyn SelfSys,
    ctx: &Ctx,
    check: bool,
    yes: bool,
    out: &mut dyn Write,
) -> anyhow::Result<i32> {
    let current = &ctx.current;
    let dir = match &ctx.method {
        Method::Script { dir } => dir.clone(),
        Method::ReadOnly { dir } => {
            writeln!(
                out,
                "needs root: {} is not writable by this user, so pooltime can't replace itself \
                 (sudo is never run). Install it where the service user can write (the install \
                 script's default, ~/.local/bin, then `pooltime service install` and `pooltime \
                 server service install` again), or update it as its owner.",
                dir.display()
            )?;
            return Ok(1);
        }
        Method::Homebrew { .. } => {
            writeln!(
                out,
                "installed with Homebrew: `pooltime update` updates it (`brew upgrade {FORMULA}`) \
                 and moves the pool; self-update is for release tarball installs"
            )?;
            return Ok(1);
        }
        Method::Cargo | Method::Dev => {
            writeln!(out, "a build from source never updates itself")?;
            return Ok(1);
        }
        Method::Unknown { why } => {
            writeln!(out, "pooltime can't replace this binary: {why}")?;
            return Ok(1);
        }
    };
    let latest = sys
        .latest()
        .await
        .context("asking GitHub for the latest release")?;
    if latest <= *current {
        writeln!(out, "pooltime {current} is the latest release")?;
        return Ok(0);
    }
    if check {
        writeln!(
            out,
            "pooltime {latest} is out (this is {current}): `pooltime server self-update` installs it"
        )?;
        return Ok(0);
    }
    let asked = if yes {
        true
    } else if ctx.tty {
        sys.confirm(&format!(
            "Update pooltime {current} -> {latest} in {}, then move the pool and restart the fleet server?",
            dir.display()
        ))
        .await?
    } else {
        false
    };
    if !asked {
        writeln!(
            out,
            "{latest} is out; nothing changed{}",
            if ctx.tty { "" } else { " (pass --yes)" }
        )?;
        return Ok(1);
    }
    let mut attempt = Attempt {
        at_ms: ctx.now_ms,
        from: current.to_string(),
        to: latest.to_string(),
        ..Default::default()
    };
    let done = |attempt: &mut Attempt, ok: bool, result: String| {
        attempt.ok = ok;
        attempt.result = result;
        sys.save(attempt);
    };
    writeln!(
        out,
        "installing pooltime {latest} into {}...",
        dir.display()
    )?;
    if let Err(e) = sys.install(&dir, &latest).await {
        writeln!(out, "not installed, nothing changed: {e:#}")?;
        done(&mut attempt, false, format!("not installed: {e:#}"));
        return Ok(1);
    }
    writeln!(
        out,
        "installed (the old binary is kept as {})",
        dir.join(crate::release::PREVIOUS).display()
    )?;
    match sys.move_pool(&dir).await {
        Ok(true) => writeln!(out, "pool: moved onto {latest} without closing its port")?,
        Ok(false) => writeln!(out, "pool: no service running")?,
        Err(e) => {
            let back = match sys.rollback(&dir) {
                Ok(()) => format!("the old binary ({current}) is back in place"),
                Err(r) => format!("putting the old binary back failed too: {r:#}"),
            };
            writeln!(
                out,
                "pool: not moved ({e:#}); it keeps serving {current}, and {back}; the fleet \
                 server was not restarted"
            )?;
            done(
                &mut attempt,
                false,
                format!("pool not moved: {e:#}; rolled back"),
            );
            return Ok(1);
        }
    }
    match sys.restart_server() {
        Ok(ServerRestart::Restarted) => {
            writeln!(out, "fleet server: restarted onto {latest}")?;
        }
        Ok(ServerRestart::NotInstalled) => writeln!(
            out,
            "fleet server: no service installed (a server inside the pool moved with it; restart \
             a `pooltime server run` yourself)"
        )?,
        Err(e) => {
            writeln!(out, "fleet server: restart failed: {e:#}")?;
            done(
                &mut attempt,
                false,
                format!("installed and the pool moved, but the fleet server: {e:#}"),
            );
            return Ok(1);
        }
    }
    writeln!(
        out,
        "pooltime {latest}: machines that follow this server update themselves within the hour"
    )?;
    done(&mut attempt, true, "updated".into());
    Ok(0)
}

/// The last attempt saved under `fleet_dir`.
pub fn load(fleet_dir: &Path) -> Option<Attempt> {
    serde_json::from_slice(&std::fs::read(fleet_dir.join(STATE_FILE)).ok()?).ok()
}

/// The real effects for the pool and fleet server of `paths`.
pub struct RealSys {
    pub paths: Paths,
}

#[async_trait]
impl SelfSys for RealSys {
    async fn latest(&self) -> anyhow::Result<Version> {
        let tag = crate::cli::update::latest_release_tag().await?;
        Version::parse(&tag).ok_or_else(|| anyhow!("the latest release has no version tag ({tag})"))
    }

    async fn install(&self, dir: &Path, version: &Version) -> anyhow::Result<()> {
        let fetch = crate::release::HttpFetch::new()?;
        crate::release::install_release(
            &fetch,
            &crate::release::release_base(),
            dir,
            version,
            &crate::release::probe_version,
        )
        .await?;
        Ok(())
    }

    fn rollback(&self, dir: &Path) -> anyhow::Result<()> {
        crate::release::rollback(dir).map(|_| ())
    }

    async fn move_pool(&self, dir: &Path) -> anyhow::Result<bool> {
        use crate::service::upgrade::Live;
        if crate::cli::update::system(&self.paths)
            .supervisor()
            .is_none()
        {
            return Ok(false);
        }
        // The new binary moves the service onto itself, as a fleet agent has it do.
        let out = tokio::process::Command::new(dir.join("pooltime"))
            .args(["update", "--service-only", "--yes"])
            .env("POOLTIME_HOME", &self.paths.home)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .context("run pooltime update --service-only")?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stdout);
            return Err(anyhow!("{}", said.trim().replace('\n', "; ")));
        }
        Ok(true)
    }

    fn restart_server(&self) -> anyhow::Result<ServerRestart> {
        use crate::fleet::service::{restart, Job, Role};
        Ok(if restart(&Job::new(Role::Server), &self.paths)? {
            ServerRestart::Restarted
        } else {
            ServerRestart::NotInstalled
        })
    }

    fn save(&self, attempt: &Attempt) {
        let dir = self.paths.fleet_dir();
        let write = serde_json::to_vec_pretty(attempt)
            .map_err(anyhow::Error::from)
            .and_then(|b| {
                crate::fleet::tls::create_private_dir(&dir)?;
                Ok(crate::fsutil::atomic_write(
                    &dir.join(STATE_FILE),
                    &b,
                    0o600,
                )?)
            });
        if let Err(e) = write {
            eprintln!("warning: could not save {STATE_FILE}: {e:#}");
        }
    }

    async fn confirm(&self, question: &str) -> anyhow::Result<bool> {
        crate::cli::client::confirm(question).await
    }
}

/// Where the timer's definitions live: the launchd plist, or the systemd `.service` and
/// `.timer`.
pub fn timer_paths(env: &crate::service::Env) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        vec![env
            .home
            .join("Library/LaunchAgents")
            .join(format!("{TIMER_LABEL}.plist"))]
    } else {
        let dir = env
            .xdg_config_home
            .clone()
            .unwrap_or_else(|| env.home.join(".config"))
            .join("systemd/user");
        vec![
            dir.join(format!("{TIMER_UNIT}.service")),
            dir.join(format!("{TIMER_UNIT}.timer")),
        ]
    }
}

/// The launchd job: `bin server self-update --yes` every [`TIMER_EVERY_SECS`].
pub fn render_timer_plist(bin: &Path, paths: &Paths, path_env: &str) -> String {
    let x = crate::fleet::service::xml;
    let log = paths.logs.join("self-update.log");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{TIMER_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
    <string>server</string>
    <string>self-update</string>
    <string>--yes</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>POOLTIME_HOME</key>
    <string>{home}</string>
    <key>PATH</key>
    <string>{path}</string>
  </dict>
  <key>StartInterval</key>
  <integer>{TIMER_EVERY_SECS}</integer>
  <key>RunAtLoad</key>
  <false/>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        bin = x(&bin.to_string_lossy()),
        home = x(&paths.home.to_string_lossy()),
        path = x(path_env),
        log = x(&log.to_string_lossy()),
    )
}

/// The systemd `.service` (one shot, in its own cgroup, so restarting the fleet server's unit
/// doesn't stop it) and `.timer` (15 minutes after boot, then every 6 hours).
pub fn render_timer_units(bin: &Path, paths: &Paths, path_env: &str) -> (String, String) {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let service = format!(
        "[Unit]\nDescription=pooltime self-update (pool and fleet server)\n\
         After=network-online.target\n\n[Service]\nType=oneshot\n\
         ExecStart={} server self-update --yes\nEnvironment={}\nEnvironment={}\n",
        quote(&bin.to_string_lossy()),
        quote(&format!("POOLTIME_HOME={}", paths.home.display())),
        quote(&format!("PATH={path_env}")),
    );
    let timer = format!(
        "[Unit]\nDescription=pooltime self-update every 6 hours\n\n[Timer]\nOnBootSec=15min\n\
         OnUnitActiveSec={}s\nRandomizedDelaySec=15min\n\n[Install]\nWantedBy=timers.target\n",
        TIMER_EVERY_SECS
    );
    (service, timer)
}

/// Install (or with `on` false, remove) the timer. Returns a line for the owner.
pub fn set_timer(paths: &Paths, on: bool) -> anyhow::Result<String> {
    use std::process::Command;
    let env = crate::service::Env::from_process(paths)?;
    let bin = crate::service::stable_bin(&env.bin);
    let files = timer_paths(&env);
    let run = |program: &str, args: &[&str]| {
        Command::new(program)
            .args(args)
            .output()
            .with_context(|| format!("run {program}"))
    };
    if cfg!(target_os = "macos") {
        let target = format!("gui/{}/{TIMER_LABEL}", env.uid);
        let _ = run("launchctl", &["bootout", &target]);
        if !on {
            let _ = std::fs::remove_file(&files[0]);
            return Ok("self-update timer removed".into());
        }
        std::fs::create_dir_all(&paths.logs)?;
        if let Some(d) = files[0].parent() {
            std::fs::create_dir_all(d)?;
        }
        let plist = render_timer_plist(&bin, paths, &crate::fleet::service::service_path());
        crate::fsutil::atomic_write(&files[0], plist.as_bytes(), 0o644)?;
        let out = run(
            "launchctl",
            &[
                "bootstrap",
                &format!("gui/{}", env.uid),
                &files[0].to_string_lossy(),
            ],
        )?;
        anyhow::ensure!(
            out.status.success(),
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    } else {
        let timer = format!("{TIMER_UNIT}.timer");
        if !on {
            let _ = run("systemctl", &["--user", "disable", "--now", &timer]);
            for f in &files {
                let _ = std::fs::remove_file(f);
            }
            let _ = run("systemctl", &["--user", "daemon-reload"]);
            return Ok("self-update timer removed".into());
        }
        if let Some(d) = files[0].parent() {
            std::fs::create_dir_all(d)?;
        }
        let (service, timer_text) =
            render_timer_units(&bin, paths, &crate::fleet::service::service_path());
        crate::fsutil::atomic_write(&files[0], service.as_bytes(), 0o644)?;
        crate::fsutil::atomic_write(&files[1], timer_text.as_bytes(), 0o644)?;
        run("systemctl", &["--user", "daemon-reload"])?;
        let out = run("systemctl", &["--user", "enable", "--now", &timer])?;
        anyhow::ensure!(
            out.status.success(),
            "systemctl enable failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(format!(
        "self-update timer on: `{} server self-update --yes` every 6 hours (logs/self-update.log \
         on macOS, `journalctl --user -u {TIMER_UNIT}` on Linux)",
        bin.display()
    ))
}

/// Whether the timer is installed.
pub fn timer_on(paths: &Paths) -> bool {
    crate::service::Env::from_process(paths)
        .map(|env| timer_paths(&env).iter().all(|p| p.exists()))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[derive(Default)]
    struct Fake {
        latest: Option<Version>,
        install_fails: bool,
        pool: Option<Result<bool, String>>,
        server: Option<ServerRestart>,
        calls: Mutex<Vec<String>>,
        saved: Mutex<Vec<Attempt>>,
    }

    impl Fake {
        fn call(&self, c: impl Into<String>) {
            self.calls.lock().unwrap().push(c.into());
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl SelfSys for Fake {
        async fn latest(&self) -> anyhow::Result<Version> {
            self.latest.clone().ok_or_else(|| anyhow!("offline"))
        }
        async fn install(&self, dir: &Path, version: &Version) -> anyhow::Result<()> {
            self.call(format!("install {} {version}", dir.display()));
            if self.install_fails {
                anyhow::bail!("checksum mismatch; not installing");
            }
            Ok(())
        }
        fn rollback(&self, dir: &Path) -> anyhow::Result<()> {
            self.call(format!("rollback {}", dir.display()));
            Ok(())
        }
        async fn move_pool(&self, dir: &Path) -> anyhow::Result<bool> {
            self.call(format!("pool {}", dir.display()));
            match self.pool.clone().unwrap_or(Ok(true)) {
                Ok(b) => Ok(b),
                Err(e) => Err(anyhow!(e)),
            }
        }
        fn restart_server(&self) -> anyhow::Result<ServerRestart> {
            self.call("server");
            Ok(match self.server {
                Some(ServerRestart::NotInstalled) => ServerRestart::NotInstalled,
                _ => ServerRestart::Restarted,
            })
        }
        fn save(&self, attempt: &Attempt) {
            self.saved.lock().unwrap().push(attempt.clone());
        }
        async fn confirm(&self, _: &str) -> anyhow::Result<bool> {
            self.call("confirm");
            Ok(false)
        }
    }

    fn ctx(method: Method) -> Ctx {
        Ctx {
            current: v("1.19.0"),
            method,
            tty: false,
            now_ms: 7,
        }
    }

    fn tarball() -> Method {
        Method::Script {
            dir: "/opt/pt".into(),
        }
    }

    async fn go(sys: &Fake, ctx: &Ctx, check: bool, yes: bool) -> (i32, String) {
        let mut out = Vec::new();
        let code = self_update(sys, ctx, check, yes, &mut out).await.unwrap();
        (code, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn installs_then_moves_the_pool_then_restarts_the_server() {
        let sys = Fake {
            latest: Some(v("1.20.0")),
            ..Default::default()
        };
        let (code, out) = go(&sys, &ctx(tarball()), false, true).await;
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            sys.calls(),
            ["install /opt/pt 1.20.0", "pool /opt/pt", "server"]
        );
        let saved = sys.saved.lock().unwrap()[0].clone();
        assert!(saved.ok);
        assert_eq!(
            (saved.from.as_str(), saved.to.as_str()),
            ("1.19.0", "1.20.0")
        );
    }

    #[tokio::test]
    async fn a_pool_that_does_not_move_gets_the_old_binary_back() {
        let sys = Fake {
            latest: Some(v("1.20.0")),
            pool: Some(Err("the new worker did not start".into())),
            ..Default::default()
        };
        let (code, out) = go(&sys, &ctx(tarball()), false, true).await;
        assert_eq!(code, 1);
        assert_eq!(
            sys.calls(),
            ["install /opt/pt 1.20.0", "pool /opt/pt", "rollback /opt/pt"]
        );
        assert!(out.contains("keeps serving 1.19.0"), "{out}");
        assert!(!sys.saved.lock().unwrap()[0].ok);
    }

    #[tokio::test]
    async fn a_bad_download_changes_nothing() {
        let sys = Fake {
            latest: Some(v("1.20.0")),
            install_fails: true,
            ..Default::default()
        };
        let (code, out) = go(&sys, &ctx(tarball()), false, true).await;
        assert_eq!(code, 1);
        assert_eq!(sys.calls(), ["install /opt/pt 1.20.0"]);
        assert!(out.contains("checksum mismatch"), "{out}");
    }

    #[tokio::test]
    async fn up_to_date_check_only_and_no_consent_change_nothing() {
        let sys = Fake {
            latest: Some(v("1.19.0")),
            ..Default::default()
        };
        let (code, out) = go(&sys, &ctx(tarball()), false, true).await;
        assert_eq!(code, 0);
        assert!(out.contains("is the latest"), "{out}");
        let sys = Fake {
            latest: Some(v("1.20.0")),
            ..Default::default()
        };
        assert_eq!(go(&sys, &ctx(tarball()), true, false).await.0, 0);
        // No terminal, no --yes.
        assert_eq!(go(&sys, &ctx(tarball()), false, false).await.0, 1);
        // A terminal: it asks, and "no" is respected.
        let tty = Ctx {
            tty: true,
            ..ctx(tarball())
        };
        assert_eq!(go(&sys, &tty, false, false).await.0, 1);
        assert_eq!(sys.calls(), ["confirm"]);
    }

    #[tokio::test]
    async fn a_root_owned_binary_needs_root_and_sudo_is_never_run() {
        let sys = Fake {
            latest: Some(v("1.20.0")),
            ..Default::default()
        };
        let m = Method::ReadOnly {
            dir: "/usr/local/bin".into(),
        };
        let (code, out) = go(&sys, &ctx(m), false, true).await;
        assert_eq!(code, 1);
        assert!(out.starts_with("needs root: /usr/local/bin"), "{out}");
        assert!(sys.calls().is_empty());
    }

    #[test]
    fn timer_units_run_self_update_with_this_home() {
        let paths = Paths::under(Path::new("/home/u/.pooltime"));
        let (service, timer) =
            render_timer_units(Path::new("/home/u/.local/bin/pooltime"), &paths, "/usr/bin");
        assert!(service.contains("Type=oneshot"));
        assert!(
            service.contains("ExecStart=\"/home/u/.local/bin/pooltime\" server self-update --yes")
        );
        assert!(service.contains("POOLTIME_HOME=/home/u/.pooltime"));
        assert!(timer.contains("OnUnitActiveSec=21600s"));
        let plist = render_timer_plist(Path::new("/x/pooltime"), &paths, "/usr/bin");
        assert!(plist.contains("<integer>21600</integer>"));
        assert!(plist.contains("<string>self-update</string>"));
    }
}
