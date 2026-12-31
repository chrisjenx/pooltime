//! Whether this machine comes back by itself, so that its sessions can: what `pooltime agent doctor`
//! says of it.

use std::path::Path;

use super::Restart;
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
    /// What it does when the power is back.
    pub power: Option<Power>,
}

/// What a Mac does when the power is back after a cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Power {
    ComesBack,
    /// `on_connect`: it has the setting "Start up when power is connected" too.
    StaysOff {
        on_connect: bool,
    },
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

/// What the power settings in `pmset -g` come to. Either of the two brings a Mac back, and
/// setting one to 1 sets the other to 0.
fn power(text: &str) -> Option<Power> {
    let on_connect = pmset(text, "autorestartatconnect");
    let after_loss = pmset(text, "autorestart");
    if on_connect == Some(true) || after_loss == Some(true) {
        return Some(Power::ComesBack);
    }
    on_connect.or(after_loss).map(|_| Power::StaysOff {
        on_connect: on_connect.is_some(),
    })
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
            power: said("pmset", &["-g"]).and_then(|s| power(&s)),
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
    if let Some(Power::StaysOff { on_connect }) = start.power {
        let setting = if on_connect {
            "autorestartatconnect"
        } else {
            "autorestart"
        };
        lines.push(Check::warn(format!(
            "after a power cut this Mac stays off until someone turns it on: sudo pmset -a \
             {setting} 1"
        )));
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
    if !last.only_woke() {
        lines.push(Check::ok(format!(
            "last restart: down at {}",
            last.summary()
        )));
    }
    for r in last.sessions.iter().filter(|r| r.failed()) {
        lines.push(Check::warn(format!(
            "{} ({}) did not resume: {}",
            r.was.name,
            r.was.job,
            r.reason()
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
            power: Some(Power::ComesBack),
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
                    power: Some(Power::StaysOff { on_connect: false }),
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
                power: Some(Power::StaysOff { on_connect: false }),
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

    /// `pmset -g` of a desktop Mac that has "Start up when power is connected", cut down.
    fn newer(on_connect: u8, autorestart: u8) -> String {
        format!(
            "System-wide power settings:\nCurrently in use:\n standby              0\n \
             Sleep On Power Button 1\n autorestartatconnect {on_connect}\n autorestart          \
             {autorestart}\n sleep                0 (sleep prevented by caffeinate)\n womp                 1\n"
        )
    }

    /// What the doctor says of the power on a Mac whose `pmset -g` prints `text`.
    fn said_of_the_power(text: &str) -> Vec<String> {
        let start = Start {
            macos: true,
            power: power(text),
            ..Start::default()
        };
        let lines = check(start, Some(MachineLocation::Remote));
        lines.iter().map(Check::to_string).collect()
    }

    #[test]
    fn either_setting_brings_a_mac_back_after_a_power_cut() {
        assert_eq!(said_of_the_power(&newer(1, 0)), Vec::<String>::new());
        assert_eq!(said_of_the_power(&newer(0, 1)), Vec::<String>::new());
        assert_eq!(
            said_of_the_power(" autorestart          1\n"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_mac_that_stays_off_is_given_the_setting_it_has() {
        for (text, command) in [
            (newer(0, 0), "sudo pmset -a autorestartatconnect 1"),
            (
                " autorestart          0\n".to_owned(),
                "sudo pmset -a autorestart 1",
            ),
        ] {
            let l = said_of_the_power(&text);
            assert!(l.len() == 1 && l[0].ends_with(command), "{l:?}");
        }
    }
}
