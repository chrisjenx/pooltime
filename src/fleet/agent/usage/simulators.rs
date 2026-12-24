//! Whose each iOS simulator is. A simulator runs under `launchd`, not under the command that
//! booted it, so two things link it to sessions: `CLAUDE_CODE_SESSION_ID` in its own environment
//! (the pooltime plugin has `simctl` pass that on, `plugins/pooltime/hooks/hooks.json`), and the
//! sessions' commands that name its device while they run.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Proc;

/// Who used one simulator since it was booted.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Users {
    /// Of its first process: another boot of the same device starts over.
    start_id: u64,
    /// The session that booted it, when it says.
    pub booted: Option<String>,
    /// Other sessions whose commands named it.
    pub others: BTreeSet<String>,
    /// The checkouts those sessions worked in, kept once they are gone.
    pub folders: BTreeSet<String>,
    /// Claude Code processes that used it and belong to no session known yet.
    pub unnamed: BTreeSet<u32>,
}

/// The booted simulators by device id. Kept in a file, as the agent restarts more often than
/// simulators do.
#[derive(Default)]
pub struct Simulators {
    known: HashMap<String, Users>,
    file: Option<PathBuf>,
}

impl Simulators {
    pub fn load(state_dir: &Path) -> Simulators {
        let file = state_dir.join("simulator-users.json");
        let known = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Simulators {
            known,
            file: Some(file),
        }
    }

    pub fn users(&self) -> &HashMap<String, Users> {
        &self.known
    }

    /// Notes who uses which simulator now. `claudes` are the sessions by the pid of their
    /// Claude Code process, `folders` where every session works, by id.
    pub fn note(
        &mut self,
        procs: &[Proc],
        claudes: &HashMap<u32, String>,
        folders: &HashMap<String, String>,
    ) {
        // A look that failed: nothing to forget.
        if procs.is_empty() {
            return;
        }
        let mut now: HashMap<String, Users> = HashMap::new();
        for p in procs {
            let Some(device) = &p.what.device else {
                continue;
            };
            let mut u = self
                .known
                .get(device)
                .filter(|u| u.start_id == p.start_id)
                .cloned()
                .unwrap_or_default();
            u.start_id = p.start_id;
            u.booted.clone_from(&p.what.session);
            now.insert(device.clone(), u);
        }
        let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
        for p in procs.iter().filter(|p| p.what.device.is_none()) {
            if p.what.names.is_empty() && !p.what.any_simulator {
                continue;
            }
            let Some(user) = user(p, &by_pid, claudes) else {
                continue;
            };
            for (device, u) in &mut now {
                if !p.what.any_simulator && !p.what.names.contains(device) {
                    continue;
                }
                match &user {
                    User::Session(id) => u.others.insert(id.clone()),
                    User::Unnamed(pid) => u.unnamed.insert(*pid),
                };
            }
        }
        for u in now.values_mut() {
            u.unnamed.retain(|pid| match claudes.get(pid) {
                Some(id) => {
                    u.others.insert(id.clone());
                    false
                }
                None => by_pid.get(pid).is_some_and(|p| p.what.kind == "claude"),
            });
            if let Some(b) = &u.booted {
                u.others.remove(b);
            }
            let ids = u.booted.iter().chain(&u.others);
            u.folders
                .extend(ids.filter_map(|id| folders.get(id)).map(|f| checkout(f)));
        }
        if now != self.known {
            self.known = now;
            self.save();
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let saved = serde_json::to_vec(&self.known)
            .map_err(std::io::Error::other)
            .and_then(|b| crate::fsutil::atomic_write(file, &b, 0o600));
        if let Err(e) = saved {
            tracing::warn!("{}: {e}", file.display());
        }
    }
}

enum User {
    Session(String),
    Unnamed(u32),
}

/// The session `p` is a command of: what the nearest process above it says. macOS hides the
/// environment of its own programs, `simctl` among them.
fn user(p: &Proc, by_pid: &HashMap<u32, &Proc>, claudes: &HashMap<u32, String>) -> Option<User> {
    let mut at = p;
    for _ in 0..32 {
        if at.what.kind == "claude" {
            return Some(match claudes.get(&at.pid) {
                Some(id) => User::Session(id.clone()),
                None => User::Unnamed(at.pid),
            });
        }
        if let Some(id) = &at.what.session {
            return Some(User::Session(id.clone()));
        }
        at = by_pid.get(&at.ppid)?;
    }
    None
}

/// The checkout a session's folder belongs to: the repository's main one, for any folder in it
/// and any of its worktrees; the folder itself outside a repository.
pub fn checkout(folder: &str) -> String {
    // Its worktree may be gone already.
    let folder = folder
        .split_once("/.claude/worktrees/")
        .map_or(folder, |(root, _)| root);
    for at in Path::new(folder).ancestors() {
        let git = at.join(".git");
        if git.is_dir() {
            return at.to_string_lossy().into_owned();
        }
        // A worktree elsewhere: `gitdir: <main>/.git/worktrees/<name>`.
        if let Ok(link) = std::fs::read_to_string(&git) {
            let main = link
                .strip_prefix("gitdir: ")
                .and_then(|l| l.split_once("/.git/worktrees/"));
            return main.map_or_else(|| at.to_string_lossy().into_owned(), |m| m.0.to_owned());
        }
    }
    folder.to_owned()
}

/// Whether a command line works on simulators without saying which by id: `simctl … booted`,
/// `xcodebuild` with a device's name. It may be any that is booted.
pub(super) fn names_none(argv: &[&str]) -> bool {
    let tool = |a: &&str| {
        a.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .any(|w| w == "simctl" || w == "xcodebuild")
    };
    named(argv).is_empty() && argv.iter().any(tool)
}

/// The device ids (upper case UUIDs, as `simctl` prints them) a command line names.
pub(super) fn named(argv: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in argv
        .iter()
        .flat_map(|a| a.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')))
    {
        let id = word.len() == 36
            && word.bytes().enumerate().all(|(i, b)| match i {
                8 | 13 | 18 | 23 => b == b'-',
                _ => b.is_ascii_digit() || (b'A'..=b'F').contains(&b),
            });
        if id && out.len() < 8 && !out.iter().any(|o| o == word) {
            out.push(word.to_owned());
        }
    }
    out
}

/// Shuts a simulator down, waiting a little for it: its processes come back when only killed.
pub fn shut_down(device: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("/usr/bin/xcrun")
        .args(["simctl", "shutdown", device])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    for _ in 0..100 {
        if let Some(status) = child.try_wait()? {
            return match status.success() {
                true => Ok(()),
                false => Err(std::io::Error::other(format!("simctl shutdown: {status}"))),
            };
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(std::io::Error::other(
        "simctl shutdown took over 10 seconds",
    ))
}

#[cfg(test)]
#[path = "simulators/tests.rs"]
mod tests;
