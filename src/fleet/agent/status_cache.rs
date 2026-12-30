//! The assistant's status line cache: `<fleet dir>/assistant-status.json`.
//!
//! The server answers each report with this machine's assistant summary
//! ([`crate::fleet::proto::ReportAnswer`]); the agent keeps it in a file so `pooltime statusline`
//! can append a short clause (`✻ 3 need you · shadow · strict`) without a network call. The file
//! holds counts, `paused`, session ids, levels and care only (never text), and is
//! `{written_at, needs_you: {profile: n}, paused, sessions: {session_id: {level, care}}}`, mode
//! 0600. No file means the assistant is off (or the server is older), and the status line says
//! nothing. The Assistant was removed, and `pooltime statusline` no longer reads the file: a server
//! that has it no more lets each agent remove it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::update::Heard;
use crate::config::{Care, Level};
use crate::fleet::proto::{MachineAssistant, ReportAnswer, SessionSetting};

/// File name under the fleet dir.
pub const FILE: &str = "assistant-status.json";
/// A cache older than this means the agent is gone: the clause is left out.
pub const STALE_AFTER: Duration = Duration::from_secs(150);
/// An unchanged summary is written again after this, so a steady state never goes stale.
pub const REFRESH_AFTER: Duration = Duration::from_secs(60);

pub fn path(fleet_dir: &Path) -> PathBuf {
    fleet_dir.join(FILE)
}

#[derive(Serialize, Deserialize)]
struct Cache {
    written_at: i64,
    #[serde(default)]
    needs_you: BTreeMap<String, u32>,
    #[serde(default)]
    paused: bool,
    #[serde(default)]
    sessions: BTreeMap<String, SessionSetting>,
}

/// Write the cache for `a` (`None`: the assistant is off, so remove the file).
pub fn write(
    fleet_dir: &Path,
    a: Option<&MachineAssistant>,
    now: OffsetDateTime,
) -> anyhow::Result<()> {
    let path = path(fleet_dir);
    let Some(a) = a else {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).context("remove the assistant status cache")
            }
            _ => Ok(()),
        };
    };
    let cache = Cache {
        written_at: now.unix_timestamp(),
        needs_you: a.needs_you.clone(),
        paused: a.paused,
        sessions: a.sessions.clone(),
    };
    let bytes = serde_json::to_vec(&cache).context("encode the assistant status cache")?;
    crate::fsutil::atomic_write_relaxed(&path, &bytes, 0o600)
        .context("write the assistant status cache")
}

/// What a report's answer body says: the assistant (`None`, and the file goes away, for an empty
/// body, `{}` or a body that is not a [`ReportAnswer`]) and what it says about the fleet's
/// version ([`Heard`]): a body that can't be read says nothing, so the last target stays.
pub fn decode_answer(body: &[u8]) -> (Option<MachineAssistant>, Heard) {
    if body.is_empty() {
        return (None, Heard::Unreadable);
    }
    match serde_json::from_slice::<ReportAnswer>(body) {
        Ok(answer) => (
            answer.assistant,
            match answer.update {
                Some(u) => Heard::Target(u),
                None => Heard::Older,
            },
        ),
        Err(_) => {
            // Not the error itself: serde's can quote a piece of the body.
            tracing::debug!("report answer not decodable");
            (None, Heard::Unreadable)
        }
    }
}

/// The cleanup times a report's answer sets for this machine; `None` for one that can't be read,
/// which changes nothing. An older server sets none.
pub fn answer_cleanup(body: &[u8]) -> Option<crate::fleet::proto::CleanupTimes> {
    let answer = serde_json::from_slice::<ReportAnswer>(body).ok()?;
    Some(answer.cleanup.valid())
}

/// What the file was last brought to.
enum Last {
    /// Removed (or known to be absent).
    Off,
    /// Written from this summary at this time.
    On(MachineAssistant, OffsetDateTime),
}

/// Keeps the cache file current from each report's answer. Remembers what it last wrote, so a
/// report whose answer changed nothing costs no file access.
pub struct Writer {
    dir: PathBuf,
    last: Option<Last>,
}

impl Writer {
    pub fn new(fleet_dir: PathBuf) -> Writer {
        Writer {
            dir: fleet_dir,
            last: None,
        }
    }

    /// Bring the file in line with `a` at `now`. It is rewritten when the summary changed, or when
    /// the file is [`REFRESH_AFTER`] old (an unchanged summary only gets a new `written_at`).
    /// On an error nothing is remembered, so the next call tries again.
    pub fn apply(
        &mut self,
        a: Option<&MachineAssistant>,
        now: OffsetDateTime,
    ) -> anyhow::Result<()> {
        match (a, &self.last) {
            (None, Some(Last::Off)) => return Ok(()),
            (Some(a), Some(Last::On(prev, at))) if a == prev && !refresh_due(*at, now) => {
                return Ok(())
            }
            _ => {}
        }
        write(&self.dir, a, now)?;
        self.last = Some(match a {
            Some(a) => Last::On(a.clone(), now),
            None => Last::Off,
        });
        Ok(())
    }
}

/// Whether a file written at `written` is due a refresh at `now` (a clock that went back counts).
fn refresh_due(written: OffsetDateTime, now: OffsetDateTime) -> bool {
    now < written || now - written >= REFRESH_AFTER
}

/// The clause for the status line of `profile`'s session `session_id`, at `now`: this profile's
/// need-you count (amber), the session's level (from `shadow` up) and care (unless `normal`), and
/// `paused`, joined with ` · `. `None` when there is nothing to say, or the file is missing,
/// unreadable or stale.
pub fn clause(
    fleet_dir: &Path,
    profile: &str,
    session_id: Option<&str>,
    now: OffsetDateTime,
) -> Option<String> {
    let bytes = std::fs::read(path(fleet_dir)).ok()?;
    let cache: Cache = serde_json::from_slice(&bytes).ok()?;
    let age = now.unix_timestamp().saturating_sub(cache.written_at);
    if age > STALE_AFTER.as_secs() as i64 {
        return None;
    }
    let mut parts = Vec::new();
    match cache.needs_you.get(profile) {
        Some(&1) => parts.push(format!("{AMBER}✻ 1 needs you{RESET}")),
        Some(&n) if n > 0 => parts.push(format!("{AMBER}✻ {n} need you{RESET}")),
        _ => {}
    }
    if let Some(s) = session_id
        .and_then(|id| cache.sessions.get(id))
        .filter(|s| s.level >= Level::Shadow)
    {
        parts.push(s.level.as_str().to_string());
        if s.care != Care::Normal {
            parts.push(s.care.as_str().to_string());
        }
    }
    if cache.paused {
        parts.push("paused".to_string());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The view's amber (`#ffc107`) in truecolor, so it doesn't depend on the terminal's palette.
const AMBER: &str = "\x1b[38;2;255;193;7m";
const RESET: &str = "\x1b[0m";

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap()
    }

    fn secs(n: i64) -> time::Duration {
        time::Duration::seconds(n)
    }

    fn setting(level: Level, care: Care) -> SessionSetting {
        SessionSetting { level, care }
    }

    fn summary(needs: &[(&str, u32)], sessions: &[(&str, Level, Care)]) -> MachineAssistant {
        MachineAssistant {
            needs_you: needs.iter().map(|(p, n)| (p.to_string(), *n)).collect(),
            paused: false,
            sessions: sessions
                .iter()
                .map(|(s, l, c)| (s.to_string(), setting(*l, *c)))
                .collect(),
        }
    }

    fn plain(s: &str) -> String {
        // Drop ANSI colour sequences.
        let mut out = String::new();
        let mut chars = s.chars();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn clause_counts_and_this_sessions_level() {
        let dir = tempfile::tempdir().unwrap();
        let a = summary(&[("default", 3)], &[("s1", Level::Shadow, Care::Strict)]);
        write(dir.path(), Some(&a), t0()).unwrap();
        let c = clause(dir.path(), "default", Some("s1"), t0()).unwrap();
        assert!(c.contains("3 need you"), "{c}");
        assert!(c.contains("shadow · strict"), "{c}");
        assert_eq!(plain(&c), "✻ 3 need you · shadow · strict");
        // The count is amber, as the view draws it (truecolor, not the palette's yellow).
        assert!(c.starts_with("\u{1b}[38;2;255;193;7m"), "{c:?}");
        // Another session (or none) gets the count but no level.
        for s in [Some("s2"), None] {
            let c = plain(&clause(dir.path(), "default", s, t0()).unwrap());
            assert_eq!(c, "✻ 3 need you");
        }
    }

    #[test]
    fn work_status_line_counts_only_work_items() {
        let dir = tempfile::tempdir().unwrap();
        let a = summary(&[("default", 2), ("claude-work", 1)], &[]);
        write(dir.path(), Some(&a), t0()).unwrap();
        let work = clause(dir.path(), "claude-work", None, t0()).unwrap();
        assert!(
            work.contains("1 needs you") && !work.contains("2 need you"),
            "{work}"
        );
        let default = clause(dir.path(), "default", None, t0()).unwrap();
        assert!(default.contains("2 need you"), "{default}");
        // A profile with no items says nothing.
        assert_eq!(clause(dir.path(), "homelab", None, t0()), None);
    }

    #[test]
    fn normal_care_is_not_shown() {
        let dir = tempfile::tempdir().unwrap();
        let a = summary(&[], &[("s1", Level::Autopilot, Care::Normal)]);
        write(dir.path(), Some(&a), t0()).unwrap();
        let c = clause(dir.path(), "default", Some("s1"), t0()).unwrap();
        assert_eq!(c, "autopilot");
        // Relaxed is shown; a level below shadow is not, whatever the care.
        let a = summary(
            &[],
            &[
                ("s1", Level::Safe, Care::Relaxed),
                ("s2", Level::Watch, Care::Strict),
                ("s3", Level::Off, Care::Normal),
            ],
        );
        write(dir.path(), Some(&a), t0()).unwrap();
        assert_eq!(
            clause(dir.path(), "default", Some("s1"), t0()).unwrap(),
            "safe · relaxed"
        );
        assert_eq!(clause(dir.path(), "default", Some("s2"), t0()), None);
        assert_eq!(clause(dir.path(), "default", Some("s3"), t0()), None);
    }

    #[test]
    fn paused_is_shown_last() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = summary(&[("default", 1)], &[("s1", Level::Shadow, Care::Normal)]);
        a.paused = true;
        write(dir.path(), Some(&a), t0()).unwrap();
        let c = clause(dir.path(), "default", Some("s1"), t0()).unwrap();
        assert_eq!(plain(&c), "✻ 1 needs you · shadow · paused");
        a.needs_you.clear();
        write(dir.path(), Some(&a), t0()).unwrap();
        assert_eq!(clause(dir.path(), "default", None, t0()).unwrap(), "paused");
    }

    #[test]
    fn nothing_to_say_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let a = summary(&[("default", 0)], &[("s1", Level::Watch, Care::Normal)]);
        write(dir.path(), Some(&a), t0()).unwrap();
        assert_eq!(clause(dir.path(), "default", Some("s1"), t0()), None);
        assert_eq!(clause(dir.path(), "default", Some("unlisted"), t0()), None);
        assert_eq!(clause(dir.path(), "default", None, t0()), None);
    }

    #[test]
    fn stale_or_missing_cache_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(clause(dir.path(), "default", None, t0()), None);
        // A directory that does not exist is the same.
        assert_eq!(
            clause(&dir.path().join("nope"), "default", None, t0()),
            None
        );
        let a = summary(&[("default", 3)], &[]);
        write(dir.path(), Some(&a), t0()).unwrap();
        assert!(clause(dir.path(), "default", None, t0() + secs(150)).is_some());
        assert_eq!(clause(dir.path(), "default", None, t0() + secs(151)), None);
    }

    #[test]
    fn corrupt_cache_is_none() {
        let dir = tempfile::tempdir().unwrap();
        for bytes in [
            &b""[..],
            b"{",
            b"not json",
            b"[]",
            b"{\"written_at\":\"x\"}",
            b"{\"written_at\":1800000000,\"needs_you\":{\"default\":\"many\"}}",
            b"{\"written_at\":1800000000,\"sessions\":{\"s1\":{\"level\":\"galaxy\",\"care\":\"x\"}}}",
            &[0xff, 0xfe, 0x00],
        ] {
            std::fs::write(path(dir.path()), bytes).unwrap();
            assert_eq!(
                clause(dir.path(), "default", Some("s1"), t0()),
                None,
                "{bytes:?}"
            );
        }
        // A directory in the file's place is unreadable, not an error.
        std::fs::remove_file(path(dir.path())).unwrap();
        std::fs::create_dir(path(dir.path())).unwrap();
        assert_eq!(clause(dir.path(), "default", None, t0()), None);
    }

    #[test]
    fn assistant_off_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = summary(&[("default", 3)], &[]);
        write(dir.path(), Some(&a), t0()).unwrap();
        assert!(path(dir.path()).exists());
        write(dir.path(), None, t0()).unwrap();
        assert!(!path(dir.path()).exists());
        assert_eq!(clause(dir.path(), "default", None, t0()), None);
        // Removing what is not there is fine.
        write(dir.path(), None, t0()).unwrap();
    }

    #[test]
    fn cache_holds_no_text_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = summary(
            &[("default", 2), ("claude-work", 1)],
            &[
                ("s1", Level::Shadow, Care::Strict),
                ("s2", Level::Safe, Care::Relaxed),
            ],
        );
        a.paused = true;
        write(dir.path(), Some(&a), t0()).unwrap();
        let v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(dir.path())).unwrap()).unwrap();
        let top: std::collections::BTreeSet<&str> =
            v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            top,
            ["needs_you", "paused", "sessions", "written_at"]
                .into_iter()
                .collect()
        );
        assert!(v["written_at"].is_i64());
        assert!(v["paused"].is_boolean());
        // Profiles map to counts, sessions to a level and a care, and nothing else.
        for n in v["needs_you"].as_object().unwrap().values() {
            assert!(n.is_u64(), "{n}");
        }
        for s in v["sessions"].as_object().unwrap().values() {
            let keys: std::collections::BTreeSet<&str> =
                s.as_object().unwrap().keys().map(String::as_str).collect();
            assert_eq!(keys, ["care", "level"].into_iter().collect());
            assert!(s["level"].is_string() && s["care"].is_string());
        }
        assert_eq!(v["sessions"]["s1"]["level"], "shadow");
        assert_eq!(v["sessions"]["s1"]["care"], "strict");
    }

    #[cfg(unix)]
    #[test]
    fn cache_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), Some(&summary(&[("default", 1)], &[])), t0()).unwrap();
        let mode = std::fs::metadata(path(dir.path()))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn answer_body_decodes_or_means_off() {
        let a = summary(&[("default", 2)], &[("s1", Level::Safe, Care::Normal)]);
        let update = crate::fleet::proto::FleetUpdate {
            version: Some("1.20.0".into()),
            server_version: "1.20.0".into(),
            ..Default::default()
        };
        let body = serde_json::to_vec(&ReportAnswer {
            update: Some(update.clone()),
            assistant: Some(a.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            decode_answer(&body),
            (Some(a), Heard::Target(update.clone()))
        );
        // Off: an empty body (a 204), `{}`, and something that is not a ReportAnswer. Only a
        // decoded body without `update` is an older server; the rest says nothing about it.
        assert_eq!(decode_answer(b"{}"), (None, Heard::Older));
        for body in [&b""[..], b"not json", b"[1,2]", b"{\"assistant\":3}"] {
            assert_eq!(decode_answer(body), (None, Heard::Unreadable), "{body:?}");
        }
        // The assistant off on a newer server: only the version target.
        let body =
            br#"{"update":{"policy":"server","version":"1.20.0","server_version":"1.20.0"}}"#;
        assert_eq!(decode_answer(body), (None, Heard::Target(update)));
    }

    #[test]
    fn writer_skips_an_unchanged_summary_until_it_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Writer::new(dir.path().to_path_buf());
        let a = summary(&[("default", 1)], &[]);
        w.apply(Some(&a), t0()).unwrap();
        let written = |dir: &Path| {
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path(dir)).unwrap()).unwrap();
            v["written_at"].as_i64().unwrap()
        };
        assert_eq!(written(dir.path()), t0().unix_timestamp());
        // Not due: the file is not touched.
        w.apply(Some(&a), t0() + secs(30)).unwrap();
        assert_eq!(written(dir.path()), t0().unix_timestamp());
        w.apply(Some(&a), t0() + secs(59)).unwrap();
        assert_eq!(written(dir.path()), t0().unix_timestamp());
        // Due: same content, new timestamp.
        w.apply(Some(&a), t0() + secs(60)).unwrap();
        assert_eq!(written(dir.path()), t0().unix_timestamp() + 60);
        // A change is written at once.
        let b = summary(&[("default", 2)], &[]);
        w.apply(Some(&b), t0() + secs(61)).unwrap();
        assert_eq!(written(dir.path()), t0().unix_timestamp() + 61);
        assert!(clause(dir.path(), "default", None, t0() + secs(61))
            .unwrap()
            .contains("2 need you"));
    }

    #[test]
    fn steady_state_is_refreshed_and_stays_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Writer::new(dir.path().to_path_buf());
        let a = summary(&[("default", 3)], &[("s1", Level::Shadow, Care::Strict)]);
        // Ten minutes of reports every 10 s with an unchanged answer: the clause never goes away.
        for i in 0..=60 {
            let now = t0() + secs(i * 10);
            w.apply(Some(&a), now).unwrap();
            let c = clause(dir.path(), "default", Some("s1"), now);
            assert!(c.is_some(), "clause gone after {} s", i * 10);
        }
        // Without the refresh it would be stale: reports stop, and 150 s later it goes quiet.
        let last = t0() + secs(600);
        assert!(clause(dir.path(), "default", Some("s1"), last + secs(150)).is_some());
        assert_eq!(
            clause(dir.path(), "default", Some("s1"), last + secs(151)),
            None
        );
    }

    #[test]
    fn writer_removes_once_when_the_assistant_goes_off_and_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = Writer::new(dir.path().to_path_buf());
        let a = summary(&[("default", 1)], &[]);
        w.apply(Some(&a), t0()).unwrap();
        w.apply(None, t0() + secs(10)).unwrap();
        assert!(!path(dir.path()).exists());
        // Off stays off without touching the disk: a file put there by someone else is left alone
        // until the next change.
        std::fs::write(path(dir.path()), b"x").unwrap();
        w.apply(None, t0() + secs(20)).unwrap();
        assert!(path(dir.path()).exists());
        // The same summary as before the pause is written again.
        w.apply(Some(&a), t0() + secs(30)).unwrap();
        assert!(clause(dir.path(), "default", None, t0() + secs(30)).is_some());
        // A fresh writer (an agent restart) removes a leftover file on its first off answer.
        let mut w = Writer::new(dir.path().to_path_buf());
        w.apply(None, t0() + secs(40)).unwrap();
        assert!(!path(dir.path()).exists());
    }

    #[test]
    fn writer_retries_after_a_failed_write() {
        let dir = tempfile::tempdir().unwrap();
        // The directory does not exist yet: the write fails, and says why without any content.
        let missing = dir.path().join("fleet");
        let mut w = Writer::new(missing.clone());
        let a = summary(&[("default", 1)], &[]);
        let e = w.apply(Some(&a), t0()).unwrap_err();
        assert!(!format!("{e:#}").contains("need"), "{e:#}");
        std::fs::create_dir(&missing).unwrap();
        // Same summary, well inside the refresh time: it is still written, since the first failed.
        w.apply(Some(&a), t0() + secs(1)).unwrap();
        assert!(clause(&missing, "default", None, t0() + secs(1)).is_some());
    }
}
