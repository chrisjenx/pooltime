//! Stand-in entry files (`<config>/sessions/<pid>.json` plus its key file) and the reader of the
//! real, live entries beside them. File format: the design spec's "Verified facts" 1 to 3.

use std::collections::HashSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::fleet::proto::PeerEntry;

/// The `peerProtocol` a stand-in advertises (and the one Claude Code 2.1.353 speaks).
pub const PEER_PROTOCOL: u64 = 1;
/// Oldest Claude Code that lists stand-ins.
pub const MIN_CLAUDE_VERSION: &str = "2.1.353";
const FALLBACK_ENTRYPOINT: &str = "cli";
const FALLBACK_PID_DOMAIN: &str = "darwin";

/// `ps -o lstart= -p PID` with `TZ=UTC`, trimmed. Err when the pid is gone.
pub fn proc_start(pid: u32) -> Result<String> {
    let out = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env_clear()
        .env("TZ", "UTC")
        .env("PATH", "/bin:/usr/bin")
        .output()
        .context("run ps")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if !out.status.success() || text.is_empty() {
        bail!("process {pid} is not running");
    }
    Ok(text.to_string())
}

/// `<pid>.<sha256 hex of procStart>.key`, the key file's name in the sessions dir.
pub fn key_file_name(pid: u32, proc_start: &str) -> String {
    format!(
        "{pid}.{}.key",
        hex::encode(Sha256::digest(proc_start.as_bytes()))
    )
}

/// Fields copied from a real local entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryTemplate {
    pub version: String,
    pub entrypoint: String,
    pub pid_domain: String,
}

impl Default for EntryTemplate {
    fn default() -> Self {
        EntryTemplate {
            version: MIN_CLAUDE_VERSION.to_string(),
            entrypoint: FALLBACK_ENTRYPOINT.to_string(),
            pid_domain: FALLBACK_PID_DOMAIN.to_string(),
        }
    }
}

/// One stand-in: a live process of ours that Claude Code lists as a peer for a remote session.
#[derive(Clone, Debug)]
pub struct StandIn {
    pub pid: u32,
    pub proc_start: String,
    pub socket: PathBuf,
    pub machine: String,
    pub remote: PeerEntry,
    pub template: EntryTemplate,
    /// Whether its name carries ` (<machine>)` ([`display_name`]).
    pub suffix: bool,
    /// It stands for a sleeping session of this very machine: it gets ids of its own
    /// ([`alias_id`]).
    pub alias: bool,
}

/// The session id a stand-in shows for the sleeping session `session_id` on that session's own
/// machine (a UUID, always the same one). Under the session's own ids Claude Code takes the
/// stand-in for the session: `claude respawn` then kills it, or refuses since the conversation
/// "is already open".
pub fn alias_id(session_id: &str) -> String {
    let h = hex::encode(Sha256::digest(
        format!("pooltime-asleep:{session_id}").as_bytes(),
    ));
    // A version 8 (custom) UUID.
    format!(
        "{}-{}-8{}-8{}-{}",
        &h[..8],
        &h[8..12],
        &h[13..16],
        &h[17..20],
        &h[20..32]
    )
}

/// The name a stand-in for `remote` (a session on `machine`) shows: the remote session's name,
/// or its first 8 session-id chars when it has none, followed by ` (<machine>)` when `suffix`.
/// The peer manager decides `suffix` (a name another session here also has, or no name).
pub fn display_name(remote: &PeerEntry, machine: &str, suffix: bool) -> String {
    let name = remote.name.trim();
    let name: String = if name.is_empty() {
        remote.session_id.chars().take(8).collect()
    } else {
        name.to_string()
    };
    if suffix {
        format!("{name} ({machine})")
    } else {
        name
    }
}

impl StandIn {
    /// Its shown name ([`display_name`]).
    pub fn display_name(&self) -> String {
        display_name(&self.remote, &self.machine, self.suffix)
    }

    /// The `<pid>.json` contents.
    pub fn entry_json(&self, now_ms: u64, name_since: u64, status_since: u64) -> Value {
        let r = &self.remote;
        let session_id = if self.alias {
            alias_id(&r.session_id)
        } else {
            r.session_id.clone()
        };
        let job_id = if self.alias || r.job_id.is_empty() {
            session_id.chars().filter(|c| *c != '-').take(8).collect()
        } else {
            r.job_id.clone()
        };
        let kind = if r.kind.is_empty() { "bg" } else { &r.kind };
        json!({
            "pid": self.pid,
            "sessionId": session_id,
            "cwd": r.cwd,
            "startedAt": r.started_at.unwrap_or(now_ms),
            "procStart": self.proc_start,
            "version": self.template.version,
            "peerProtocol": PEER_PROTOCOL,
            "peerFeatures": [],
            "kind": kind,
            "entrypoint": self.template.entrypoint,
            "pidDomain": self.template.pid_domain,
            "messagingSocketPath": self.socket.to_string_lossy(),
            "name": self.display_name(),
            "nameSince": name_since,
            "jobId": job_id,
            "nameSource": "user",
            "updatedAt": now_ms,
            "status": r.status,
            "statusUpdatedAt": status_since,
            "unwatched": true,
            "pooltimePeer": {"machine": self.machine, "v": 1},
        })
    }
}

fn private_file_options() -> std::fs::OpenOptions {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true).mode(0o600);
    o
}

/// Rewrite only `<pid>.json` (temp + rename, 0600), leaving the key file and its token alone.
/// For updates after [`write_files`].
pub fn write_entry(sessions_dir: &Path, pid: u32, entry: &Value) -> Result<()> {
    let tmp = sessions_dir.join(format!("{pid}.json.tmp"));
    let _ = std::fs::remove_file(&tmp);
    private_file_options()
        .open(&tmp)
        .and_then(|mut f| f.write_all(entry.to_string().as_bytes()))
        .context("write entry file")?;
    std::fs::rename(&tmp, sessions_dir.join(format!("{pid}.json")))
        .context("publish entry file")?;
    Ok(())
}

/// Write the key file (0600, `create_new`) with a new token, then the entry. Once, at start;
/// updates use [`write_entry`] so the token stays put.
pub fn write_files(sessions_dir: &Path, s: &StandIn, entry: &Value) -> Result<()> {
    std::fs::create_dir_all(sessions_dir).context("create sessions dir")?;
    let key_path = sessions_dir.join(key_file_name(s.pid, &s.proc_start));
    // A leftover of the same pid and start time is the same process: replace it.
    let _ = std::fs::remove_file(&key_path);
    let key = json!({
        "peerToken": crate::util::random_hex(16),
        "procStart": s.proc_start,
        "pidDomain": s.template.pid_domain,
    });
    private_file_options()
        .open(&key_path)
        .and_then(|mut f| f.write_all(key.to_string().as_bytes()))
        .context("write key file")?;

    write_entry(sessions_dir, s.pid, entry)
}

/// Remove the entry and every `<pid>.*.key`. Best effort.
pub fn remove_files(sessions_dir: &Path, pid: u32) {
    let _ = std::fs::remove_file(sessions_dir.join(format!("{pid}.json")));
    let _ = std::fs::remove_file(sessions_dir.join(format!("{pid}.json.tmp")));
    let prefix = format!("{pid}.");
    let Ok(rd) = std::fs::read_dir(sessions_dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&prefix) && name.ends_with(".key") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A real (not stand-in) live session entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEntry {
    pub pid: u32,
    pub session_id: String,
    pub job_id: String,
    pub name: String,
    pub status: String,
    pub kind: String,
    pub cwd: String,
    pub started_at: Option<u64>,
    pub socket: PathBuf,
    pub peer_protocol: Option<u64>,
    pub version: Option<String>,
    pub entrypoint: Option<String>,
    pub pid_domain: Option<String>,
}

/// `<dir>/<pid>.json` files: (pid, path).
fn entry_files(dir: &Path) -> Vec<(u32, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(u32, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let stem = name.to_str()?.strip_suffix(".json")?;
            if stem.is_empty() || !stem.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((stem.parse().ok()?, e.path()))
        })
        .collect();
    out.sort();
    out
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists.
    let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// `cc-socks` or `cc-socks-<n>`.
fn is_cc_socks_dir(name: &str) -> bool {
    match name.strip_prefix("cc-socks") {
        Some("") => true,
        Some(rest) => rest
            .strip_prefix('-')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
        None => false,
    }
}

/// Whether `socket` is directly in a `cc-socks` or `cc-socks-<n>` dir.
pub fn socket_under_cc_socks(socket: &Path) -> bool {
    socket
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .is_some_and(is_cc_socks_dir)
}

fn str_field(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Real live sessions in `dir`. Reads `<pid>.json` only; skips marker entries, `skip_pids`, dead
/// pids, a `procStart` that isn't the process's own, and sockets outside a `cc-socks` dir.
/// `proc_start_of` is injectable for tests.
pub fn read_live(
    dir: &Path,
    skip_pids: &HashSet<u32>,
    proc_start_of: &dyn Fn(u32) -> Option<String>,
) -> Vec<LiveEntry> {
    read_entries(dir, skip_pids, proc_start_of, true)
}

/// [`read_live`] keeping entries whose socket is outside a `cc-socks` dir (the version gate
/// refuses a profile that has any).
pub fn read_live_any_socket(
    dir: &Path,
    skip_pids: &HashSet<u32>,
    proc_start_of: &dyn Fn(u32) -> Option<String>,
) -> Vec<LiveEntry> {
    read_entries(dir, skip_pids, proc_start_of, false)
}

fn read_entries(
    dir: &Path,
    skip_pids: &HashSet<u32>,
    proc_start_of: &dyn Fn(u32) -> Option<String>,
    cc_socks_only: bool,
) -> Vec<LiveEntry> {
    let mut out = Vec::new();
    for (pid, path) in entry_files(dir) {
        if skip_pids.contains(&pid) || !pid_alive(pid) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if v.get("pooltimePeer").is_some() {
            continue;
        }
        if v.get("pid")
            .and_then(Value::as_u64)
            .is_some_and(|p| p != u64::from(pid))
        {
            continue;
        }
        let Some(recorded) = v.get("procStart").and_then(Value::as_str) else {
            continue;
        };
        if proc_start_of(pid).as_deref() != Some(recorded) {
            continue;
        }
        let Some(socket) = str_field(&v, "messagingSocketPath").map(PathBuf::from) else {
            continue;
        };
        if cc_socks_only && !socket_under_cc_socks(&socket) {
            continue;
        }
        let Some(session_id) = str_field(&v, "sessionId").filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(LiveEntry {
            pid,
            session_id,
            job_id: str_field(&v, "jobId").unwrap_or_default(),
            name: str_field(&v, "name").unwrap_or_default(),
            status: str_field(&v, "status").unwrap_or_default(),
            kind: str_field(&v, "kind").unwrap_or_default(),
            cwd: str_field(&v, "cwd").unwrap_or_default(),
            started_at: v.get("startedAt").and_then(Value::as_u64),
            socket,
            peer_protocol: v.get("peerProtocol").and_then(Value::as_u64),
            version: str_field(&v, "version"),
            entrypoint: str_field(&v, "entrypoint"),
            pid_domain: str_field(&v, "pidDomain"),
        });
    }
    out
}

/// Whether `<sessions_dir>/<pid>.json` is a stand-in's entry (it carries the marker).
pub fn is_standin(sessions_dir: &Path, pid: u32) -> bool {
    std::fs::read_to_string(sessions_dir.join(format!("{pid}.json")))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .is_some_and(|v| v.get("pooltimePeer").is_some())
}

/// Every `<pid>.json` carrying the stand-in marker: (pid, entry path).
pub fn marked_entries(dir: &Path) -> Vec<(u32, PathBuf)> {
    entry_files(dir)
        .into_iter()
        .filter(|(_, path)| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .is_some_and(|v| v.get("pooltimePeer").is_some())
        })
        .collect()
}

/// Version, entrypoint and pid domain from the first live entry that has them, else the verified
/// constants.
pub fn template_from(live: &[LiveEntry]) -> EntryTemplate {
    let fallback = EntryTemplate::default();
    EntryTemplate {
        version: live
            .iter()
            .find_map(|l| l.version.clone())
            .unwrap_or(fallback.version),
        entrypoint: live
            .iter()
            .find_map(|l| l.entrypoint.clone())
            .unwrap_or(fallback.entrypoint),
        pid_domain: live
            .iter()
            .find_map(|l| l.pid_domain.clone())
            .unwrap_or(fallback.pid_domain),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn stand_in() -> StandIn {
        StandIn {
            pid: 4242,
            proc_start: "Sat Dec 19 10:00:00 2026".into(),
            socket: PathBuf::from("/tmp/cc-socks/standin-1.sock"),
            machine: "mini-1".into(),
            remote: PeerEntry {
                profile: "default".into(),
                session_id: "0a1b2c3d-1111-2222-3333-444455556666".into(),
                job_id: "job12345".into(),
                name: "fix ci".into(),
                status: "idle".into(),
                kind: "interactive".into(),
                cwd: "/Users/me/proj".into(),
                started_at: Some(1_700_000_000_000),
            },
            template: EntryTemplate::default(),
            suffix: true,
            alias: false,
        }
    }

    #[test]
    fn a_sleeping_session_of_this_machine_gets_ids_of_its_own() {
        let mut s = stand_in();
        let own = s.entry_json(1, 1, 1);
        s.alias = true;
        let e = s.entry_json(1, 1, 1);
        let (sid, job) = (
            e["sessionId"].as_str().unwrap(),
            e["jobId"].as_str().unwrap(),
        );
        assert_ne!(e["sessionId"], own["sessionId"]);
        assert_ne!(e["jobId"], own["jobId"]);
        assert_eq!(sid, alias_id(&s.remote.session_id), "always the same one");
        assert_eq!((sid.len(), &sid[..8]), (36, job));
        assert_eq!(e["name"], own["name"]);
    }

    #[test]
    fn entry_has_every_verified_field() {
        let v = stand_in().entry_json(1_800_000_000_000, 1_800_000_000_001, 1_800_000_000_002);
        let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort();
        let mut want = vec![
            "pid",
            "sessionId",
            "cwd",
            "startedAt",
            "procStart",
            "version",
            "peerProtocol",
            "peerFeatures",
            "kind",
            "entrypoint",
            "pidDomain",
            "messagingSocketPath",
            "name",
            "nameSince",
            "jobId",
            "nameSource",
            "updatedAt",
            "status",
            "statusUpdatedAt",
            "unwatched",
            "pooltimePeer",
        ];
        want.sort();
        assert_eq!(keys, want);
        assert_eq!(v["peerFeatures"], json!([]));
        assert_eq!(v["unwatched"], json!(true));
        assert_eq!(v["name"], "fix ci (mini-1)");
        assert_eq!(v["pid"], 4242);
        assert_eq!(v["peerProtocol"], 1);
        assert_eq!(v["jobId"], "job12345");
        assert_eq!(v["kind"], "interactive");
        assert_eq!(v["cwd"], "/Users/me/proj");
        assert_eq!(v["startedAt"], 1_700_000_000_000u64);
        assert_eq!(v["updatedAt"], 1_800_000_000_000u64);
        assert_eq!(v["nameSince"], 1_800_000_000_001u64);
        assert_eq!(v["statusUpdatedAt"], 1_800_000_000_002u64);
        assert_eq!(v["nameSource"], "user");
        assert_eq!(v["version"], "2.1.353");
        assert_eq!(v["entrypoint"], "cli");
        assert_eq!(v["pidDomain"], "darwin");
        assert_eq!(v["pooltimePeer"], json!({"machine": "mini-1", "v": 1}));
    }

    #[test]
    fn entry_defaults_for_empty_remote_fields() {
        let mut s = stand_in();
        s.remote.job_id.clear();
        s.remote.kind.clear();
        s.remote.started_at = None;
        let v = s.entry_json(99, 1, 2);
        assert_eq!(v["jobId"], "0a1b2c3d");
        assert_eq!(v["kind"], "bg");
        assert_eq!(v["startedAt"], 99);
    }

    #[test]
    fn display_name_falls_back_to_short_id() {
        let mut s = stand_in();
        s.remote.name = "  ".into();
        assert_eq!(s.display_name(), "0a1b2c3d (mini-1)");
        s.suffix = false;
        assert_eq!(s.display_name(), "0a1b2c3d");
    }

    #[test]
    fn display_name_drops_the_machine_unless_asked() {
        let mut s = stand_in();
        s.suffix = false;
        assert_eq!(s.display_name(), "fix ci");
        assert_eq!(s.entry_json(1, 1, 1)["name"], "fix ci");
        assert_eq!(s.entry_json(1, 1, 1)["pooltimePeer"]["machine"], "mini-1");
        assert_eq!(display_name(&s.remote, "mini-1", true), "fix ci (mini-1)");
    }

    #[test]
    fn key_file_is_0600_and_named_by_sha256_of_proc_start() {
        let dir = tempfile::tempdir().unwrap();
        let s = stand_in();
        let entry = s.entry_json(1, 1, 1);
        write_files(dir.path(), &s, &entry).unwrap();

        let name = key_file_name(s.pid, &s.proc_start);
        assert_eq!(
            name,
            format!(
                "4242.{}.key",
                hex::encode(Sha256::digest(s.proc_start.as_bytes()))
            )
        );
        let key = dir.path().join(&name);
        assert_eq!(
            std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let k: Value = serde_json::from_str(&std::fs::read_to_string(&key).unwrap()).unwrap();
        let token = k["peerToken"].as_str().unwrap();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(k["procStart"], s.proc_start);
        assert_eq!(k["pidDomain"], "darwin");

        let ep = dir.path().join("4242.json");
        assert_eq!(
            std::fs::metadata(&ep).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let e: Value = serde_json::from_str(&std::fs::read_to_string(&ep).unwrap()).unwrap();
        assert_eq!(e, entry);
        assert!(!dir.path().join("4242.json.tmp").exists());
        // Rewriting (a status update) works over the existing files.
        write_files(dir.path(), &s, &s.entry_json(2, 1, 2)).unwrap();
    }

    #[test]
    fn write_entry_leaves_the_key_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let s = stand_in();
        write_files(dir.path(), &s, &s.entry_json(1, 1, 1)).unwrap();
        let key = dir.path().join(key_file_name(s.pid, &s.proc_start));
        let before = std::fs::read(&key).unwrap();
        let next = s.entry_json(2, 1, 2);
        write_entry(dir.path(), s.pid, &next).unwrap();
        assert_eq!(std::fs::read(&key).unwrap(), before);
        let ep = dir.path().join("4242.json");
        let e: Value = serde_json::from_str(&std::fs::read_to_string(&ep).unwrap()).unwrap();
        assert_eq!(e, next);
        assert_eq!(
            std::fs::metadata(&ep).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!dir.path().join("4242.json.tmp").exists());
    }

    #[test]
    fn remove_files_removes_entry_and_keys() {
        let dir = tempfile::tempdir().unwrap();
        let s = stand_in();
        write_files(dir.path(), &s, &s.entry_json(1, 1, 1)).unwrap();
        std::fs::write(dir.path().join("4242.deadbeef.key"), "{}").unwrap();
        std::fs::write(dir.path().join("4243.json"), "{}").unwrap();
        std::fs::write(dir.path().join("42421.abc.key"), "{}").unwrap();
        remove_files(dir.path(), 4242);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, vec!["42421.abc.key", "4243.json"]);
        remove_files(dir.path(), 4242); // idempotent
    }

    fn live_json(pid: u32, proc_start: &str, socket: &str, marked: bool) -> Value {
        let mut v = json!({
            "pid": pid, "sessionId": format!("sess-{pid}"), "cwd": "/Users/me/p",
            "startedAt": 5, "procStart": proc_start, "version": "2.1.400",
            "peerProtocol": 1, "kind": "bg", "entrypoint": "sdk-cli", "pidDomain": "darwin",
            "messagingSocketPath": socket, "name": "real", "jobId": "j", "status": "busy",
        });
        if marked {
            v["pooltimePeer"] = json!({"machine": "m", "v": 1});
        }
        v
    }

    #[test]
    fn read_live_skips_marked_dead_mismatched_and_foreign_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let dead = 2_000_000_000u32;
        let put = |pid: u32, v: Value| {
            std::fs::write(dir.path().join(format!("{pid}.json")), v.to_string()).unwrap();
        };
        // 1: good (own pid). 2: dead. 3: foreign socket. 4: marker. 5: procStart mismatch.
        put(me, live_json(me, "START", "/tmp/cc-socks-3/a.sock", false));
        put(
            dead,
            live_json(dead, "START", "/tmp/cc-socks/b.sock", false),
        );
        let spawn = || {
            std::process::Command::new("/bin/sleep")
                .arg("30")
                .spawn()
                .unwrap()
        };
        let (mut c3, mut c4, mut c5) = (spawn(), spawn(), spawn());
        let (p3, p4, p5) = (c3.id(), c4.id(), c5.id());
        put(p3, live_json(p3, "START", "/tmp/other/c.sock", false));
        put(p4, live_json(p4, "START", "/tmp/cc-socks/d.sock", true));
        put(p5, live_json(p5, "OTHER", "/tmp/cc-socks/e.sock", false));
        std::fs::write(dir.path().join("notes.json"), "{}").unwrap();
        std::fs::write(dir.path().join("77.abc.key"), "{}").unwrap();

        let ps = |_pid: u32| Some("START".to_string());
        let live = read_live(dir.path(), &HashSet::new(), &ps);
        for c in [&mut c3, &mut c4, &mut c5] {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Only the own-pid entry survives.
        assert_eq!(live.len(), 1, "{live:?}");
        let l = &live[0];
        assert_eq!(l.pid, me);
        assert_eq!(l.session_id, format!("sess-{me}"));
        assert_eq!(l.socket, PathBuf::from("/tmp/cc-socks-3/a.sock"));
        assert_eq!(l.status, "busy");
        assert_eq!(l.started_at, Some(5));
        assert_eq!(l.version.as_deref(), Some("2.1.400"));

        // skip_pids drops it; an unknown procStart drops it.
        let skip: HashSet<u32> = [me].into();
        assert!(read_live(dir.path(), &skip, &ps).is_empty());
        assert!(read_live(dir.path(), &HashSet::new(), &|_| None).is_empty());

        assert_eq!(
            marked_entries(dir.path()),
            vec![(p4, dir.path().join(format!("{p4}.json")))]
        );

        let t = template_from(&live);
        assert_eq!(t.version, "2.1.400");
        assert_eq!(t.entrypoint, "sdk-cli");
        assert_eq!(template_from(&[]), EntryTemplate::default());
    }

    #[test]
    fn cc_socks_dir_names() {
        assert!(is_cc_socks_dir("cc-socks"));
        assert!(is_cc_socks_dir("cc-socks-12"));
        assert!(!is_cc_socks_dir("cc-socks-"));
        assert!(!is_cc_socks_dir("cc-socks-x"));
        assert!(!is_cc_socks_dir("cc-socksx"));
        assert!(!is_cc_socks_dir("tmp"));
    }

    #[test]
    fn proc_start_of_dead_pid_is_err() {
        assert!(proc_start(2_000_000_000).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn proc_start_of_self_matches_ps_format() {
        let s = proc_start(std::process::id()).unwrap();
        // "Sat Dec 19 10:00:00 2026"
        let b = s.as_bytes();
        assert_eq!(b.len(), 24, "{s:?}");
        let alpha = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_alphabetic);
        let digit = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
        assert!(
            b[0].is_ascii_uppercase() && alpha(1..3) && b[3] == b' ',
            "{s:?}"
        );
        assert!(
            b[4].is_ascii_uppercase() && alpha(5..7) && b[7] == b' ',
            "{s:?}"
        );
        assert!(
            (b[8] == b' ' || b[8].is_ascii_digit()) && b[9].is_ascii_digit(),
            "{s:?}"
        );
        assert!(b[10] == b' ' && digit(11..13) && b[13] == b':', "{s:?}");
        assert!(
            digit(14..16) && b[16] == b':' && digit(17..19) && b[19] == b' ',
            "{s:?}"
        );
        assert!(digit(20..24), "{s:?}");
    }
}
