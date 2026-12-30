//! The fleet server as the version authority: which pooltime version its machines follow (the
//! update policy, `pooltime server update-policy`), and each machine's versions and last update,
//! kept on disk so `pooltime server tokens` lists them with no server running.
//!
//! Both live in the fleet dir: `update-policy.json` (`{"target": "server"}`, `"latest"` or a
//! version) and `machine-versions.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::fleet::proto::{FleetUpdate, MachineInfo, MachineReport, MachineUpdate, TargetPolicy};
use crate::version::Version;

pub const POLICY_FILE: &str = "update-policy.json";
pub const VERSIONS_FILE: &str = "machine-versions.json";
/// The first release whose agents follow their fleet server's version. A pin below it (1.19.0
/// and older follow GitHub's newest release) would put machines on a release that goes back to
/// installing the newest release, and then back to the pin, over and over, so it is refused.
pub const FIRST_FOLLOWING_RELEASE: &str = "1.20.0";
/// An unchanged machine's entry is written again at most this often (its `seen` time).
const SEEN_EVERY_MS: u64 = 60 * 60 * 1000;

/// Which version the fleet's machines run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Policy {
    /// The fleet server's own version (the default).
    #[default]
    Server,
    /// The newest release.
    Latest,
    /// This version, even when machines are newer.
    Pinned(Version),
}

impl Policy {
    /// `server`, `latest` or a version (`1.28.0`, `v1.28.0`) no older than
    /// [`FIRST_FOLLOWING_RELEASE`] or the first signed release
    /// ([`crate::release::FIRST_SIGNED_RELEASE`]): this pooltime installs only signed releases,
    /// so machines would fail to go to an older pin every hour.
    pub fn parse(s: &str) -> Result<Policy, String> {
        let p = Policy::parse_saved(s)?;
        if let Policy::Pinned(v) = &p {
            if let Some(why) = crate::release::unsigned_release(v) {
                return Err(why);
            }
        }
        Ok(p)
    }

    /// As [`Policy::parse`], but a pin from before signing that was saved by an older release
    /// still loads: its machines that run an older release stay on it, and newer ones report
    /// why they can't go back to it ([`crate::fleet::agent::update::plan`]).
    fn parse_saved(s: &str) -> Result<Policy, String> {
        match s.trim() {
            "server" => Ok(Policy::Server),
            "latest" => Ok(Policy::Latest),
            v => {
                let v = Version::parse(v)
                    .ok_or_else(|| format!("{v}: expected server, latest or a version"))?;
                let floor = Version::parse(FIRST_FOLLOWING_RELEASE).expect("valid");
                if v < floor {
                    return Err(format!(
                        "{v} is older than {floor}, the first release that follows the fleet \
                         server's version: its agents would update past the pin again"
                    ));
                }
                Ok(Policy::Pinned(v))
            }
        }
    }

    /// As `update-policy --target` takes it.
    pub fn label(&self) -> String {
        match self {
            Policy::Server => "server".into(),
            Policy::Latest => "latest".into(),
            Policy::Pinned(v) => v.to_string(),
        }
    }

    /// The version machines go to, when it isn't "the newest release".
    pub fn target(&self, server_version: &str) -> Option<String> {
        match self {
            Policy::Server => Some(server_version.to_owned()),
            Policy::Latest => None,
            Policy::Pinned(v) => Some(v.to_string()),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PolicyJson {
    target: String,
}

/// The saved policy under `fleet_dir`: the default (`server`) when none is saved. A file that
/// can't be read is an error.
pub fn load(fleet_dir: &Path) -> anyhow::Result<Policy> {
    let path = fleet_dir.join(POLICY_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Policy::Server),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let j: PolicyJson =
        serde_json::from_slice(&bytes).with_context(|| format!("reading {}", path.display()))?;
    Policy::parse_saved(&j.target).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))
}

pub fn save(fleet_dir: &Path, policy: &Policy) -> anyhow::Result<()> {
    crate::fleet::tls::create_private_dir(fleet_dir)?;
    let path = fleet_dir.join(POLICY_FILE);
    let bytes = serde_json::to_vec_pretty(&PolicyJson {
        target: policy.label(),
    })?;
    crate::fsutil::atomic_write(&path, &bytes, 0o600)
        .with_context(|| format!("writing {}", path.display()))
}

/// The policy file, read again when its modification time changes, so `update-policy` applies
/// to a running server at once. A file that can't be read keeps the policy it last had.
pub struct PolicyFile {
    dir: Option<PathBuf>,
    seen: Option<Option<SystemTime>>,
    policy: Policy,
}

impl PolicyFile {
    /// `dir: None`: always the default.
    pub fn new(dir: Option<PathBuf>) -> PolicyFile {
        PolicyFile {
            dir,
            seen: None,
            policy: Policy::Server,
        }
    }

    pub fn current(&mut self) -> Policy {
        let Some(dir) = &self.dir else {
            return self.policy.clone();
        };
        let mtime = std::fs::metadata(dir.join(POLICY_FILE))
            .ok()
            .and_then(|m| m.modified().ok());
        if self.seen == Some(mtime) {
            return self.policy.clone();
        }
        self.seen = Some(mtime);
        match load(dir) {
            Ok(p) => {
                if p != self.policy {
                    tracing::info!(target = %p.label(), "fleet update policy");
                }
                self.policy = p;
            }
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "fleet update policy unreadable; keeping the last one");
            }
        }
        self.policy.clone()
    }
}

/// What agents are told: the policy's version (the server's own by default), and the newest
/// Claude Code any online machine runs.
pub fn fleet_update(
    policy: &Policy,
    server_version: &str,
    machines: &[MachineInfo],
) -> FleetUpdate {
    let newest = machines
        .iter()
        .filter(|m| m.online)
        .flat_map(|m| {
            m.cc_version
                .iter()
                .chain(m.profiles.iter().filter_map(|p| p.claude_version.as_ref()))
        })
        .filter_map(|v| Version::parse(v))
        .max();
    FleetUpdate {
        policy: match policy {
            Policy::Server => TargetPolicy::Server,
            Policy::Latest => TargetPolicy::Latest,
            Policy::Pinned(_) => TargetPolicy::Pinned,
        },
        version: policy.target(server_version),
        server_version: server_version.to_owned(),
        claude_code_newest: newest.map(|v| v.to_string()),
        nudge_ms: None,
        waits: None,
    }
}

/// One machine's versions as the server last heard them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineVersions {
    pub pooltime: Option<String>,
    pub claude_code: Option<String>,
    pub update: Option<MachineUpdate>,
    /// Unix milliseconds of the report this came from (rounded to [`SEEN_EVERY_MS`]).
    pub seen_ms: u64,
}

/// `machine-versions.json`: every machine's [`MachineVersions`], written when they change.
pub struct VersionBook {
    path: Option<PathBuf>,
    machines: BTreeMap<String, MachineVersions>,
}

impl VersionBook {
    /// The book under `fleet_dir` (`None`: kept in memory only).
    pub fn open(fleet_dir: Option<&Path>) -> VersionBook {
        let path = fleet_dir.map(|d| d.join(VERSIONS_FILE));
        let machines = fleet_dir.map(read_versions).unwrap_or_default();
        VersionBook { path, machines }
    }

    /// Take `report` from `machine` at `now_ms`; the file is written when anything but the time
    /// changed, or the entry's time is an hour old.
    pub fn record(&mut self, machine: &str, report: &MachineReport, now_ms: u64) {
        let next = MachineVersions {
            pooltime: report.pooltime_version.clone(),
            claude_code: report.cc_version.clone(),
            update: report.update.clone(),
            seen_ms: now_ms,
        };
        let due = match self.machines.get(machine) {
            Some(prev) => {
                prev.pooltime != next.pooltime
                    || prev.claude_code != next.claude_code
                    || prev.update != next.update
                    || now_ms.saturating_sub(prev.seen_ms) >= SEEN_EVERY_MS
            }
            None => true,
        };
        if !due {
            return;
        }
        self.machines.insert(machine.to_owned(), next);
        self.save();
    }

    pub fn rename_machine(&mut self, old: &str, new: &str) {
        if let Some(v) = self.machines.remove(old) {
            self.machines.insert(new.to_owned(), v);
            self.save();
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let write = serde_json::to_vec_pretty(&self.machines)
            .map_err(anyhow::Error::from)
            .and_then(|b| Ok(crate::fsutil::atomic_write_relaxed(path, &b, 0o600)?));
        if let Err(e) = write {
            tracing::warn!(error = %format!("{e:#}"), "could not save machine versions");
        }
    }
}

/// `machine-versions.json` under `fleet_dir` (empty when there is none or it can't be read).
pub fn read_versions(fleet_dir: &Path) -> BTreeMap<String, MachineVersions> {
    std::fs::read(fleet_dir.join(VERSIONS_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// `pooltime 1.19.0 · Claude Code 2.1.400 · update failed: …` for a machine's listing.
pub fn versions_line(v: &MachineVersions) -> String {
    let mut parts = vec![
        format!("pooltime {}", v.pooltime.as_deref().unwrap_or("?")),
        format!("Claude Code {}", v.claude_code.as_deref().unwrap_or("?")),
    ];
    if let Some(u) = &v.update {
        parts.push(update_words(u));
    }
    parts.join(" · ")
}

/// `auto-update off`, `update current`, `update failed: … (to 1.19.0)`.
pub fn update_words(u: &MachineUpdate) -> String {
    use crate::fleet::proto::UpdateState;
    if !u.auto_update || u.state == UpdateState::Off {
        return "auto-update off".into();
    }
    let mut s = format!("update {}", u.state.label());
    if let Some(t) = u
        .target
        .as_deref()
        .filter(|_| u.state != UpdateState::Current)
    {
        s.push_str(&format!(" (to {t})"));
    }
    if let Some(d) = u
        .detail
        .as_deref()
        .filter(|_| u.state != UpdateState::Current)
    {
        s.push_str(&format!(": {d}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{ProfileInfo, UpdateState};

    #[test]
    fn policies_parse_and_old_pins_are_refused() {
        assert_eq!(Policy::parse("server"), Ok(Policy::Server));
        assert_eq!(Policy::parse("latest"), Ok(Policy::Latest));
        assert_eq!(
            Policy::parse("v1.28.0"),
            Ok(Policy::Pinned(Version::parse("1.28.0").unwrap()))
        );
        // Releases from before signing can't be installed by this pooltime.
        assert!(Policy::parse("1.27.0")
            .unwrap_err()
            .contains("older than 1.28.0, the first signed release"));
        assert!(Policy::parse("1.20.0")
            .unwrap_err()
            .contains("first signed release"));
        // 1.19.0 is the release before this code: its agents follow GitHub's newest release.
        assert!(Policy::parse("1.19.0")
            .unwrap_err()
            .contains("older than 1.20.0"));
        assert!(Policy::parse("1.18.0").unwrap_err().contains("older than"));
        assert!(Policy::parse("newest").is_err());
        assert_eq!(Policy::parse("2.0.1").unwrap().label(), "2.0.1");
        assert_eq!(Policy::Server.target("1.20.0").as_deref(), Some("1.20.0"));
        assert_eq!(Policy::Latest.target("1.20.0"), None);
    }

    #[test]
    fn the_policy_file_round_trips_and_a_change_applies_at_once() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(load(d.path()).unwrap(), Policy::Server);
        let mut f = PolicyFile::new(Some(d.path().to_path_buf()));
        assert_eq!(f.current(), Policy::Server);
        save(d.path(), &Policy::Latest).unwrap();
        // A new mtime (some filesystems keep whole seconds).
        let later = SystemTime::now() + std::time::Duration::from_secs(5);
        filetime::set_file_mtime(
            d.path().join(POLICY_FILE),
            filetime::FileTime::from_system_time(later),
        )
        .unwrap();
        assert_eq!(f.current(), Policy::Latest);
        // A pin from before signing saved by an older release still loads.
        std::fs::write(d.path().join(POLICY_FILE), r#"{"target": "1.25.0"}"#).unwrap();
        assert_eq!(
            load(d.path()).unwrap(),
            Policy::Pinned(Version::parse("1.25.0").unwrap())
        );
        save(d.path(), &Policy::Latest).unwrap();
        // Broken: the last good one stays.
        std::fs::write(d.path().join(POLICY_FILE), "{").unwrap();
        filetime::set_file_mtime(
            d.path().join(POLICY_FILE),
            filetime::FileTime::from_system_time(later + std::time::Duration::from_secs(5)),
        )
        .unwrap();
        assert_eq!(f.current(), Policy::Latest);
    }

    #[test]
    fn agents_are_told_the_target_and_the_newest_claude_code_online() {
        let m = |name: &str, online: bool, cc: &str, profile_cc: &str| MachineInfo {
            name: name.into(),
            online,
            cc_version: Some(cc.into()),
            profiles: vec![ProfileInfo {
                claude_version: Some(profile_cc.into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let machines = [
            m("a", true, "2.1.9", "2.1.10"),
            m("b", true, "2.1.100", "garbage"),
            m("c", false, "9.9.9", "9.9.9"),
        ];
        let u = fleet_update(&Policy::Server, "1.20.0", &machines);
        assert_eq!(u.policy, TargetPolicy::Server);
        assert_eq!(u.version.as_deref(), Some("1.20.0"));
        assert_eq!(u.server_version, "1.20.0");
        assert_eq!(u.claude_code_newest.as_deref(), Some("2.1.100"));
        let u = fleet_update(&Policy::Latest, "1.20.0", &[]);
        assert_eq!(
            (u.policy, u.version, u.claude_code_newest),
            (TargetPolicy::Latest, None, None)
        );
    }

    #[test]
    fn the_book_is_written_when_versions_change_and_read_back() {
        let d = tempfile::tempdir().unwrap();
        let mut book = VersionBook::open(Some(d.path()));
        let mut r = MachineReport {
            pooltime_version: Some("1.19.0".into()),
            cc_version: Some("2.1.400".into()),
            ..Default::default()
        };
        book.record("mini-a", &r, 1_000);
        assert_eq!(read_versions(d.path())["mini-a"].seen_ms, 1_000);
        // Same versions a minute later: not written.
        book.record("mini-a", &r, 61_000);
        assert_eq!(read_versions(d.path())["mini-a"].seen_ms, 1_000);
        r.update = Some(MachineUpdate {
            auto_update: true,
            state: UpdateState::Failed,
            target: Some("1.20.0".into()),
            detail: Some("needs root".into()),
            attempt_ms: Some(60_000),
            result: None,
        });
        book.record("mini-a", &r, 62_000);
        let back = read_versions(d.path());
        assert_eq!(
            versions_line(&back["mini-a"]),
            "pooltime 1.19.0 · Claude Code 2.1.400 · update failed (to 1.20.0): needs root"
        );
        // Survives a restart.
        let book = VersionBook::open(Some(d.path()));
        assert_eq!(book.machines.len(), 1);
    }
}
