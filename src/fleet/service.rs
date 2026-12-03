//! The fleet agent and server as background services: a launchd user agent on macOS, a systemd
//! user unit on Linux. Each runs `pooltime agent run` / `pooltime server run ...` with this
//! `POOLTIME_HOME`, restarts when it exits, and starts at login.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context};

use crate::config::Paths;
use crate::fsutil::atomic_write;
use crate::service::{stable_bin, Env};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Agent,
    Server,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Agent => "fleet-agent",
            Role::Server => "fleet-server",
        }
    }

    fn label(self) -> String {
        format!("dev.pooltime.{}", self.name())
    }

    fn unit(self) -> String {
        format!("pooltime-{}.service", self.name())
    }
}

/// Where the service definition lives.
pub fn definition_path(role: Role, env: &Env) -> PathBuf {
    if cfg!(target_os = "macos") {
        env.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", role.label()))
    } else {
        env.xdg_config_home
            .clone()
            .unwrap_or_else(|| env.home.join(".config"))
            .join("systemd/user")
            .join(role.unit())
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn render_plist(role: Role, bin: &Path, args: &[String], paths: &Paths) -> String {
    let log = paths.logs.join(format!("{}.log", role.name()));
    let argv: String = std::iter::once(bin.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|a| format!("    <string>{}</string>\n", xml(&a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{argv}  </array>
  <key>EnvironmentVariables</key>
  <dict>
    <key>POOLTIME_HOME</key>
    <string>{home}</string>
    <key>PATH</key>
    <string>{path}</string>
  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        label = role.label(),
        home = xml(&paths.home.to_string_lossy()),
        path = xml(&service_path()),
        log = xml(&log.to_string_lossy()),
    )
}

pub fn render_unit(role: Role, bin: &Path, args: &[String], paths: &Paths) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let exec: Vec<String> = std::iter::once(bin.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|a| quote(&a))
        .collect();
    format!(
        "[Unit]\nDescription=pooltime {name}\nAfter=network-online.target\n\n[Service]\n\
         ExecStart={exec}\nEnvironment={home}\nEnvironment={path}\nRestart=always\nRestartSec=10\n\n\
         [Install]\nWantedBy=default.target\n",
        name = role.name(),
        exec = exec.join(" "),
        home = quote(&format!("POOLTIME_HOME={}", paths.home.display())),
        path = quote(&format!("PATH={}", service_path())),
    )
}

/// The `PATH` the service runs with: this shell's, so `claude`, `git` and `ssh` resolve as they
/// do for the user.
fn service_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into())
}

fn run(program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("run {program}"))
}

/// Install (or replace) and start the service running `args`; returns the definition's path.
pub fn install(role: Role, args: &[String], paths: &Paths) -> anyhow::Result<PathBuf> {
    let env = Env::from_process(paths)?;
    let bin = stable_bin(&env.bin);
    std::fs::create_dir_all(&paths.logs).context("create the log directory")?;
    let path = definition_path(role, &env);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    if cfg!(target_os = "macos") {
        let target = format!("gui/{}/{}", env.uid, role.label());
        let _ = run("launchctl", &["bootout", &target]);
        atomic_write(
            &path,
            render_plist(role, &bin, args, paths).as_bytes(),
            0o644,
        )?;
        let domain = format!("gui/{}", env.uid);
        let out = run(
            "launchctl",
            &["bootstrap", &domain, &path.to_string_lossy()],
        )?;
        if !out.status.success() {
            bail!(
                "launchctl bootstrap failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    } else {
        atomic_write(
            &path,
            render_unit(role, &bin, args, paths).as_bytes(),
            0o644,
        )?;
        run("systemctl", &["--user", "daemon-reload"])?;
        let out = run("systemctl", &["--user", "enable", "--now", &role.unit()])?;
        if !out.status.success() {
            bail!(
                "systemctl enable failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let _ = run("systemctl", &["--user", "restart", &role.unit()]);
    }
    Ok(path)
}

/// Stop the service and remove its definition; returns whether one was installed.
pub fn uninstall(role: Role, paths: &Paths) -> anyhow::Result<bool> {
    let env = Env::from_process(paths)?;
    let path = definition_path(role, &env);
    if cfg!(target_os = "macos") {
        let _ = run(
            "launchctl",
            &["bootout", &format!("gui/{}/{}", env.uid, role.label())],
        );
    } else {
        let _ = run("systemctl", &["--user", "disable", "--now", &role.unit()]);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("remove {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> Paths {
        Paths::under(Path::new("/h/.pooltime"))
    }

    #[test]
    fn the_plist_runs_the_role_with_this_home_and_logs() {
        let args = vec![
            "server".to_string(),
            "run".into(),
            "--advertise".into(),
            "a&b".into(),
        ];
        let p = render_plist(Role::Server, Path::new("/bin/pooltime"), &args, &paths());
        assert!(p.contains("<string>dev.pooltime.fleet-server</string>"));
        assert!(p.contains("<string>/bin/pooltime</string>\n    <string>server</string>"));
        assert!(p.contains("<string>a&amp;b</string>"));
        assert!(p.contains("<string>/h/.pooltime</string>"));
        assert!(p.contains("fleet-server.log"));
    }

    #[test]
    fn the_unit_restarts_and_quotes_its_arguments() {
        let args = vec!["agent".to_string(), "run".into()];
        let u = render_unit(Role::Agent, Path::new("/bin/pooltime"), &args, &paths());
        assert!(u.contains("ExecStart=\"/bin/pooltime\" \"agent\" \"run\""));
        assert!(u.contains("Environment=\"POOLTIME_HOME=/h/.pooltime\""));
        assert!(u.contains("Restart=always"));
    }
}
