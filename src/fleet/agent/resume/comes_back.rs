//! Whether this machine comes back by itself, so that its sessions can: what `pooltime agent doctor`
//! says of it.

use std::path::Path;

use super::{Restart, Step};
use crate::fleet::agent::doctor::Check;
use crate::fleet::proto::MachineLocation;

/// What the machine says of its own start. `None`: it doesn't say, or has no such setting.
#[derive(Clone, Copy, Debug, Default)]
pub struct Start {
    pub macos: bool,
    /// The agent starts at boot, with nobody logged in.
    pub headless: Option<bool>,
    /// The disk is locked until somebody unlocks it.
    pub filevault: Option<bool>,
    /// Somebody is logged in by itself.
    pub auto_login: Option<bool>,
    /// It turns itself on when the power is back.
    pub power: Option<bool>,
}

fn said(program: &str, args: &[&str]) -> Option<String> {
    let mut c = std::process::Command::new(program);
    c.args(args).stdin(std::process::Stdio::null());
    let out = c.output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The value of `key` in what `pmset -g` prints.
fn pmset(text: &str, key: &str) -> Option<bool> {
    let mut lines = text.lines().map(str::split_whitespace);
    let mut its = lines.find(|l| l.clone().next() == Some(key))?;
    Some(its.nth(1)? != "0")
}

/// Ask this machine. Blocking.
pub fn look() -> Start {
    use crate::fleet::service::{status, Job, Role, Status};
    let paths = crate::config::Paths::resolve();
    let at = match status(&Job::new(Role::Agent), &paths) {
        Ok(Status::Installed { at, .. }) => Some(at),
        _ => None,
    };
    if cfg!(target_os = "macos") {
        let user = [
            "read",
            "/Library/Preferences/com.apple.loginwindow",
            "autoLoginUser",
        ];
        return Start {
            macos: true,
            headless: at.map(|at| at.starts_with("/Library/LaunchDaemons")),
            filevault: said("fdesetup", &["status"]).map(|s| s.contains("FileVault is On")),
            auto_login: Some(said("defaults", &user).is_some_and(|s| !s.trim().is_empty())),
            power: said("pmset", &["-g"]).and_then(|s| pmset(&s, "autorestart")),
        };
    }
    let user = std::env::var("USER").unwrap_or_default();
    let linger = said("loginctl", &["show-user", &user, "-p", "Linger", "--value"]);
    Start {
        headless: at.and(linger).map(|l| l.trim() == "yes"),
        ..Start::default()
    }
}

/// The lines about `start`, on a machine at `location`.
pub fn check(start: Start, location: Option<MachineLocation>) -> Vec<Check> {
    // At a laptop its owner is there to log in.
    if location == Some(MachineLocation::Local) {
        return vec![Check::ok(
            "after a restart the agent runs once you have logged in here",
        )];
    }
    let mut lines = Vec::new();
    if start.filevault == Some(true) {
        lines.push(Check::warn(
            "after a restart this Mac waits for someone to unlock its disk (FileVault is on), and no \
             session goes on before that",
        ));
    }
    match (start.headless, start.auto_login) {
        (Some(false), Some(false)) => lines.push(Check::warn(
            "after a restart nothing runs here until someone logs in: turn on automatic login \
             (System Settings, Users & Groups), or pooltime agent service install --headless",
        )),
        (Some(false), None) => lines.push(Check::warn(
            "after a restart nothing runs here until someone logs in: loginctl enable-linger",
        )),
        _ => {}
    }
    if start.power == Some(false) {
        lines.push(Check::warn(
            "after a power cut this Mac stays off until someone turns it on: sudo pmset -a \
             autorestart 1",
        ));
    }
    if lines.is_empty() && start.headless.is_some() {
        lines.push(Check::ok(
            "this machine comes back by itself after a restart",
        ));
    }
    lines
}

/// Whether sessions go on by themselves, and what came of the last time.
pub fn sessions(on: bool, state_dir: &Path) -> Vec<Check> {
    if !on {
        return vec![Check::ok(
            "sessions stay as they are after a restart (pooltime agent set --auto-resume on)",
        )];
    }
    let mut lines = vec![Check::ok("sessions go on by themselves after a restart")];
    let Some(last) = Restart::load(state_dir) else {
        return lines;
    };
    lines.push(Check::ok(format!(
        "last restart: down at {}",
        last.summary()
    )));
    for r in last.sessions.iter().filter(|r| r.step == Step::GaveUp) {
        lines.push(Check::warn(format!(
            "{} ({}) was given up: {}",
            r.was.name,
            r.was.job,
            r.why.as_deref().unwrap_or("?")
        )));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_keeps_a_machine_from_coming_back_is_said() {
        let mac = Start {
            macos: true,
            headless: Some(false),
            filevault: Some(false),
            auto_login: Some(true),
            power: Some(true),
        };
        let lines = |s: Start| -> Vec<String> {
            let all = check(s, Some(MachineLocation::Remote));
            all.iter().map(Check::to_string).collect()
        };
        assert_eq!(
            lines(mac),
            ["✓ this machine comes back by itself after a restart"]
        );
        for (s, has) in [
            (
                Start {
                    filevault: Some(true),
                    ..mac
                },
                "FileVault",
            ),
            (
                Start {
                    auto_login: Some(false),
                    ..mac
                },
                "automatic login",
            ),
            (
                Start {
                    power: Some(false),
                    ..mac
                },
                "autorestart 1",
            ),
            (
                Start {
                    headless: Some(false),
                    ..Start::default()
                },
                "enable-linger",
            ),
        ] {
            let l = lines(s);
            assert!(
                l.len() == 1 && l[0].starts_with('!') && l[0].contains(has),
                "{l:?}"
            );
        }
        let headless = Start {
            headless: Some(true),
            auto_login: Some(false),
            ..mac
        };
        assert_eq!(lines(headless).len(), 1);
        assert_eq!(lines(Start::default()), Vec::<String>::new());
        assert!(check(
            Start {
                power: Some(false),
                ..mac
            },
            Some(MachineLocation::Local)
        )[0]
        .to_string()
        .starts_with('✓'));
    }

    #[test]
    fn pmset_is_read_by_the_whole_name() {
        let text = " autorestartatconnect 1\n autorestart          0\n";
        assert_eq!(pmset(text, "autorestart"), Some(false));
        assert_eq!(pmset(" sleep 1\n", "autorestart"), None);
    }
}
