//! The files of the launcher, all in the agent's fleet dir:
//!
//! ```text
//! launcher/pooltime          what launchd or systemd starts; stays the same across releases
//! slots/<version>/pooltime   the version that runs, and the one before it
//! slots/<version>/installed  where that binary was copied from
//! slots.json                 which is which (written by the launcher alone)
//! slots.next.json            what an install wants instead; the launcher takes it when it starts
//! launcher.json              what runs now, for `agent doctor` and the move to the launcher
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::version::Version;

const NEXT: &str = "slots.next.json";
/// How long a slot nothing names yet is left alone.
const NEW_FOR: std::time::Duration = std::time::Duration::from_secs(15 * 60);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Slots {
    /// The version that runs, unless one is on trial.
    pub current: String,
    /// The one before it, to go back to.
    pub previous: Option<String>,
    /// The version that runs now and hasn't passed its trial.
    pub trial: Option<String>,
    /// Versions that didn't work here, and why.
    pub refused: BTreeMap<String, String>,
}

/// What the launcher runs now.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Now {
    /// The launcher's pid and version.
    pub pid: u32,
    pub version: String,
    /// The agent's.
    pub worker: Option<u32>,
    pub worker_version: String,
    /// The server has accepted a report from this worker.
    pub heard: bool,
}

pub fn launcher_bin(fleet: &Path) -> PathBuf {
    fleet.join("launcher/pooltime")
}

pub fn slots_dir(fleet: &Path) -> PathBuf {
    fleet.join("slots")
}

pub fn slot_bin(fleet: &Path, version: &str) -> PathBuf {
    slots_dir(fleet).join(version).join("pooltime")
}

fn read<T: serde::de::DeserializeOwned>(at: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(at).ok()?).ok()
}

fn write<T: Serialize>(at: &Path, v: &T) -> anyhow::Result<()> {
    crate::fsutil::atomic_write(at, &serde_json::to_vec_pretty(v)?, 0o600)
        .with_context(|| format!("write {}", at.display()))?;
    Ok(())
}

impl Slots {
    pub fn load(fleet: &Path) -> Option<Slots> {
        read(&fleet.join("slots.json"))
    }

    /// The version an install wants, unless the launcher has changed its slots since: it went on
    /// without starting again (an install whose root steps never ran), and this is out of date.
    fn next(fleet: &Path) -> Option<String> {
        let at = |f: &str| std::fs::metadata(fleet.join(f)).and_then(|m| m.modified());
        let asked = at(NEXT).ok()?;
        if at("slots.json").is_ok_and(|t| t > asked) {
            return None;
        }
        read(&fleet.join(NEXT))
    }

    /// Run `version` from now on.
    fn install(&mut self, fleet: &Path, version: &str) {
        self.refused.remove(version);
        if self.current != version {
            let before = std::mem::replace(&mut self.current, version.to_owned());
            self.previous = Some(before).filter(|b| slot_bin(fleet, b).is_file());
        }
        self.trial = None;
    }

    /// Take over what an install left, when it did.
    pub fn take_next(fleet: &Path) -> anyhow::Result<()> {
        if let Some(v) = Slots::next(fleet).filter(|v| slot_bin(fleet, v).is_file()) {
            let mut s = Slots::load(fleet).unwrap_or_default();
            s.install(fleet, &v);
            s.save(fleet)?;
        }
        match std::fs::remove_file(fleet.join(NEXT)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub fn save(&self, fleet: &Path) -> anyhow::Result<()> {
        write(&fleet.join("slots.json"), self)
    }

    /// What is there: as saved, without versions whose binary is gone. When that leaves nothing
    /// to run, the newest slot.
    pub fn found(fleet: &Path) -> Option<Slots> {
        let there = |v: &String| slot_bin(fleet, v).is_file();
        let mut s = Slots::load(fleet).unwrap_or_default();
        s.trial = s.trial.filter(there);
        s.previous = s.previous.filter(there);
        if s.current.is_empty() || !there(&s.current) {
            s.current = s.previous.take().or_else(|| s.trial.take()).or_else(|| {
                let mut all: Vec<Version> = std::fs::read_dir(slots_dir(fleet))
                    .ok()?
                    .flatten()
                    .filter_map(|e| Version::parse(e.file_name().to_str()?))
                    .filter(|v| there(&v.to_string()))
                    .collect();
                all.sort();
                all.pop().map(|v| v.to_string())
            })?;
        }
        Some(s)
    }

    /// Remove the slots nothing needs. One changed in the last minutes may be about to be used.
    pub fn prune(&self, fleet: &Path) {
        let next = Slots::next(fleet);
        for e in std::fs::read_dir(slots_dir(fleet))
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name();
            let keep = [
                Some(&self.current),
                self.previous.as_ref(),
                self.trial.as_ref(),
                next.as_ref(),
            ]
            .into_iter()
            .flatten()
            .any(|v| name == v.as_str());
            let old = std::fs::metadata(e.path())
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > NEW_FOR));
            if !keep && old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

impl Now {
    pub fn load(fleet: &Path) -> Option<Now> {
        read(&fleet.join("launcher.json"))
    }

    pub fn save(&self, fleet: &Path) -> anyhow::Result<()> {
        write(&fleet.join("launcher.json"), self)
    }
}

/// Copy `from` to `to` as a program, in one step: a process that runs what was there keeps it.
pub(crate) fn copy_program(from: &Path, to: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let dir = to.parent().context("no folder")?;
    let staged = dir.join(format!(".pooltime.tmp.{}", std::process::id()));
    let r = std::fs::copy(from, &staged)
        .and_then(|_| {
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
            std::fs::File::open(&staged)?.sync_all()?;
            std::fs::rename(&staged, to)?;
            crate::fsutil::fsync_dir(dir)
        })
        .with_context(|| format!("copy {} to {}", from.display(), to.display()));
    if r.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    r
}

/// Put the binary `bin` in the slot of `version`. `installed` is where pooltime is installed: what
/// an update replaces.
pub fn fill(fleet: &Path, version: &str, bin: &Path, installed: &Path) -> anyhow::Result<()> {
    crate::fsutil::create_private_dir(&slots_dir(fleet))?;
    let to = slot_bin(fleet, version);
    crate::fsutil::create_private_dir(&slots_dir(fleet).join(version))?;
    copy_program(bin, &to)?;
    let from = to.with_file_name("installed");
    crate::fsutil::atomic_write(&from, installed.to_string_lossy().as_bytes(), 0o600)
        .with_context(|| format!("write {}", from.display()))?;
    Ok(())
}

/// Have the launcher run `bin`, of `version`, from its next start on, and put the launcher itself
/// there. One that runs now is left alone: until it starts again it goes on with what it has.
///
/// With `keep_launcher` the launcher that is there stays: launchd may hold a loaded job to it.
pub fn set_up(
    fleet: &Path,
    version: &str,
    bin: &Path,
    installed: &Path,
    keep_launcher: bool,
) -> anyhow::Result<()> {
    crate::fsutil::create_private_dir(fleet)?;
    fill(fleet, version, bin, installed)?;
    let launcher = launcher_bin(fleet);
    if !(keep_launcher && launcher.is_file()) {
        crate::fsutil::create_private_dir(&fleet.join("launcher"))?;
        copy_program(bin, &launcher)?;
    }
    write(&fleet.join(NEXT), &version)
}

/// Remove everything the launcher keeps.
pub fn remove(fleet: &Path) {
    let _ = std::fs::remove_dir_all(fleet.join("launcher"));
    let _ = std::fs::remove_dir_all(slots_dir(fleet));
    for f in ["slots.json", NEXT, "launcher.json"] {
        let _ = std::fs::remove_file(fleet.join(f));
    }
}

/// Where the binary `exe` was installed, when `exe` is a slot's or the launcher's copy of it.
pub fn installed_from(exe: &Path) -> Option<PathBuf> {
    let slot = exe.parent()?;
    if slot.parent()?.file_name()? != "slots" {
        return None;
    }
    let s = std::fs::read_to_string(slot.join("installed")).ok()?;
    let p = PathBuf::from(s.trim_end_matches('\n'));
    p.is_absolute().then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bin(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, name).unwrap();
        p
    }

    /// Every slot was made an hour ago.
    fn aged(fleet: &Path) {
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for e in std::fs::read_dir(slots_dir(fleet)).unwrap() {
            let d = std::fs::File::open(e.unwrap().path()).unwrap();
            d.set_modified(then).unwrap();
        }
    }

    #[test]
    fn a_setup_can_be_read_back_and_knows_where_it_came_from() {
        let d = tempfile::tempdir().unwrap();
        let fleet = d.path().join("fleet");
        let keg = Path::new("/opt/homebrew/Cellar/pooltime/1.70.0/bin/pooltime");
        set_up(&fleet, "1.70.0", &bin(d.path(), "a"), keg, false).unwrap();
        Slots::take_next(&fleet).unwrap();
        let s = Slots::found(&fleet).unwrap();
        assert_eq!((s.current.as_str(), &s.previous), ("1.70.0", &None));
        assert!(launcher_bin(&fleet).is_file());
        let slot = slot_bin(&fleet, "1.70.0");
        assert_eq!(installed_from(&slot).as_deref(), Some(keg));
        assert_eq!(installed_from(keg), None);
        // Set up again by a newer version: the one before is kept to go back to.
        set_up(&fleet, "1.71.0", &bin(d.path(), "b"), keg, true).unwrap();
        // The launcher that runs now doesn't notice, nor does it remove what comes next.
        let old = Slots::found(&fleet).unwrap();
        assert_eq!(old.current, "1.70.0");
        aged(&fleet);
        old.prune(&fleet);
        assert_eq!(std::fs::read(launcher_bin(&fleet)).unwrap(), b"a");
        Slots::take_next(&fleet).unwrap();
        let s = Slots::found(&fleet).unwrap();
        assert_eq!(s.current, "1.71.0");
        assert_eq!(s.previous.as_deref(), Some("1.70.0"));
        // An install that was never finished, and updates since: those count.
        set_up(&fleet, "1.70.0", &bin(d.path(), "a"), keg, true).unwrap();
        std::fs::File::options()
            .append(true)
            .open(fleet.join(NEXT))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(9))
            .unwrap();
        s.save(&fleet).unwrap();
        Slots::take_next(&fleet).unwrap();
        assert_eq!(Slots::load(&fleet).unwrap(), s);
        assert!(!fleet.join(NEXT).exists());
        remove(&fleet);
        assert_eq!(Slots::found(&fleet), None);
    }

    #[test]
    fn what_is_missing_is_not_run() {
        let d = tempfile::tempdir().unwrap();
        let fleet = d.path();
        let from = bin(d.path(), "x");
        for v in ["1.9.0", "1.10.0", "1.8.0"] {
            fill(fleet, v, &from, &from).unwrap();
        }
        // No slots.json: the newest, by number.
        assert_eq!(Slots::found(fleet).unwrap().current, "1.10.0");
        let mut s = Slots {
            current: "2.0.0".into(),
            previous: Some("1.9.0".into()),
            trial: Some("3.0.0".into()),
            ..Default::default()
        };
        s.save(fleet).unwrap();
        let f = Slots::found(fleet).unwrap();
        assert_eq!(
            (f.current.as_str(), f.previous, f.trial),
            ("1.9.0", None, None)
        );
        s.current = "1.10.0".into();
        s.prune(fleet);
        assert!(slot_bin(fleet, "1.8.0").is_file(), "it is new");
        aged(fleet);
        s.prune(fleet);
        assert!(slot_bin(fleet, "1.9.0").is_file() && slot_bin(fleet, "1.10.0").is_file());
        assert!(!slot_bin(fleet, "1.8.0").exists());
    }
}
