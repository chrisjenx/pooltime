//! The cleanup log (`<state dir>/cleanup-log.json`): every removal and failure the cleaners made,
//! plus one summary per pass that counts what each cleaner kept (or, for the process reaper,
//! spared) by reason. Bounded by count and age, rewritten atomically after each pass. The format
//! is the one the design fixes for every later part (`docs/superpowers/specs/2026-12-19-fleet-cleanup-design.md`,
//! "Log format").

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Decisions kept of each cleaner, newest last: a busy one must not push out another's.
pub const MAX_DECISIONS: usize = 1_000;
/// Pass summaries kept.
pub const MAX_PASSES: usize = 500;
/// Nothing older than this is kept.
pub const MAX_AGE_MS: u64 = 30 * 24 * 3600 * 1000;

pub const FILE: &str = "cleanup-log.json";

/// What a cleaner did with one target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Removed,
    /// Moved into a trash folder, deleted after a grace period.
    Trashed,
    /// A backup ref (`refs/pooltime/kept/…`) was written before a removal.
    BackedUp,
    /// A stale `git worktree lock` was lifted by the pass that then removed the worktree.
    Unlocked,
    Failed,
    /// A process was stopped (the process reaper, Part 4).
    Reaped,
    /// A process candidate was left running (the process reaper, Part 4).
    Spared,
    /// Kept; only in dry-run output and the per-pass counts, never logged one by one.
    Kept,
    /// Would have been removed: a dry run, or a cleaner in report mode.
    WouldRemove,
    #[serde(other)]
    Unknown,
}

/// One target and what was done with it, and why.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    /// Unix milliseconds.
    pub at: u64,
    pub cleaner: String,
    /// A path, or `pid <n> <argv0>` for a process.
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// How many targets inside `target` this stands for; unset for one, `target` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    pub action: Action,
    #[serde(default)]
    pub why: Vec<String>,
}

impl Decision {
    /// Whether the log keeps it one by one (removals, failures and the like; never "kept"). What
    /// the process cleaner would stop is kept too: it is gone from the machine by the time
    /// anyone asks, and only the log can show whether stopping it would have been right.
    pub fn logged(&self) -> bool {
        match self.action {
            Action::Kept | Action::Spared => false,
            Action::WouldRemove => self.cleaner == super::processes::ID,
            _ => true,
        }
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What one cleaner did in one pass.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanerCounts {
    pub removed: u32,
    pub kept: u32,
    pub failed: u32,
    /// Not looked at this pass (its tool ran, a probe failed, report mode).
    pub skipped: u32,
    /// Bytes freed (or, on a dry run, that would be).
    pub bytes: u64,
    /// Targets a cleaner in report mode would have removed, and their bytes.
    #[serde(skip_serializing_if = "is_zero")]
    pub would_remove: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub would_bytes: u64,
    /// Kept (or spared) targets counted by their first reason.
    pub kept_why: BTreeMap<String, u32>,
}

/// One pass: when, why it ran, and per cleaner counts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PassSummary {
    pub at: u64,
    /// `normal`, `low` or `critical` (only `normal` until disk tiers land).
    pub tier: String,
    pub dry_run: bool,
    /// What started it: none for a scheduled pass, else the event (`pr-merged`, `stopped`,
    /// `removed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    pub cleaners: BTreeMap<String, CleanerCounts>,
}

impl PassSummary {
    /// Count `decisions` into a summary.
    pub fn of(at: u64, dry_run: bool, event: Option<&str>, decisions: &[Decision]) -> Self {
        let mut s = PassSummary {
            at,
            tier: "normal".into(),
            dry_run,
            event: event.map(str::to_owned),
            cleaners: BTreeMap::new(),
        };
        for d in decisions {
            let c = s.cleaners.entry(d.cleaner.clone()).or_default();
            let n = d.count.unwrap_or(1);
            match d.action {
                Action::WouldRemove if !dry_run => {
                    c.would_remove += u64::from(n);
                    c.would_bytes = c.would_bytes.saturating_add(d.bytes.unwrap_or(0));
                }
                Action::Removed | Action::Trashed | Action::Reaped | Action::WouldRemove => {
                    c.removed += n;
                    c.bytes = c.bytes.saturating_add(d.bytes.unwrap_or(0));
                }
                Action::Kept | Action::Spared => {
                    c.kept += n;
                    let why = d.why.first().cloned().unwrap_or_else(|| "kept".into());
                    *c.kept_why.entry(why).or_default() += n;
                }
                Action::Failed => c.failed += n,
                Action::BackedUp | Action::Unlocked | Action::Unknown => {}
            }
        }
        s
    }
}

/// The log as stored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Log {
    pub version: u32,
    pub decisions: Vec<Decision>,
    pub passes: Vec<PassSummary>,
}

impl Log {
    pub fn path(state_dir: &Path) -> PathBuf {
        state_dir.join(FILE)
    }

    /// The log at `path`; empty when there is none or it can't be read (a log is never worth
    /// failing a pass for).
    pub fn load(path: &Path) -> Log {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    /// Add a pass's logged decisions and its summary, then drop what is too old or too many.
    pub fn add(&mut self, decisions: &[Decision], summary: PassSummary, now: u64) {
        self.version = 1;
        self.decisions
            .extend(decisions.iter().filter(|d| d.logged()).cloned());
        self.passes.push(summary);
        self.trim(now);
    }

    /// Drop entries older than [`MAX_AGE_MS`], then the oldest beyond the count limits. An older
    /// pooltime wrote a line for each entry of a cache; those count like any other.
    pub fn trim(&mut self, now: u64) {
        let cutoff = now.saturating_sub(MAX_AGE_MS);
        self.decisions.retain(|d| d.at >= cutoff);
        self.passes.retain(|p| p.at >= cutoff);
        self.decisions.sort_by_key(|d| d.at);
        self.passes.sort_by_key(|p| p.at);
        let mut extra: BTreeMap<String, usize> = BTreeMap::new();
        for d in &self.decisions {
            *extra.entry(d.cleaner.clone()).or_default() += 1;
        }
        extra.retain(|_, n| {
            *n = n.saturating_sub(MAX_DECISIONS);
            *n > 0
        });
        // The oldest come first.
        self.decisions.retain(|d| match extra.get_mut(&d.cleaner) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        });
        let extra = self.passes.len().saturating_sub(MAX_PASSES);
        self.passes.drain(..extra);
    }

    /// Write it atomically (0600).
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::fsutil::atomic_write(path, &bytes, 0o600)
    }

    /// Append one pass to the log at `path` (load, add, save).
    pub fn append(
        path: &Path,
        decisions: &[Decision],
        summary: PassSummary,
        now: u64,
    ) -> std::io::Result<()> {
        // The process cleaner writes from a task of its own.
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut log = Log::load(path);
        log.add(decisions, summary, now);
        log.save(path)
    }

    /// Bytes freed since `since` (Unix ms).
    pub fn freed_since(&self, since: u64) -> u64 {
        self.decisions
            .iter()
            .filter(|d| d.at >= since && matches!(d.action, Action::Removed | Action::Trashed))
            .filter_map(|d| d.bytes)
            .sum()
    }
}

/// `/tmp (40 entries)` for a decision that stands for several targets.
fn target_text(d: &Decision) -> String {
    match d.count {
        Some(n) => format!("{} ({n} entries)", d.target),
        None => d.target.clone(),
    }
}

/// Human lines for `pooltime agent cleanup --log`, oldest first, then what cleaners in report
/// mode would have removed on the last scheduled pass.
pub fn describe(log: &Log) -> Vec<String> {
    let mut lines: Vec<String> = log
        .decisions
        .iter()
        .map(|d| {
            let when = time::OffsetDateTime::from_unix_timestamp((d.at / 1000) as i64)
                .ok()
                .and_then(|t| {
                    t.format(&time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .unwrap_or_else(|| d.at.to_string());
            let size = d
                .bytes
                .map(|b| format!(" [{}]", crate::util::human_bytes(b, false)))
                .unwrap_or_default();
            format!(
                "{when}  {:<9} {:<12} {}{size}: {}",
                serde_json::to_value(d.action)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default(),
                d.cleaner,
                target_text(d),
                d.why.join(", ")
            )
        })
        .collect();
    let last = log.passes.iter().rev().find(|p| p.event.is_none());
    for (id, c) in last.iter().flat_map(|p| &p.cleaners) {
        if c.would_remove > 0 {
            lines.push(format!(
                "report mode: {id} would remove {} [{}], keeps {}",
                c.would_remove,
                crate::util::human_bytes(c.would_bytes, false),
                c.kept
            ));
        }
    }
    if lines.is_empty() {
        lines.push("the cleanup log is empty".into());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(at: u64, action: Action, why: &str) -> Decision {
        Decision {
            at,
            cleaner: "worktrees".into(),
            target: format!("/wt/{at}"),
            bytes: Some(10),
            count: None,
            action,
            why: vec![why.into()],
        }
    }

    const NOW: u64 = 1_796_073_776_760;

    #[test]
    fn kept_decisions_are_counted_not_logged() {
        let ds = [
            d(NOW, Action::Removed, "merged"),
            d(NOW, Action::Kept, "in use"),
            d(NOW, Action::Kept, "in use"),
            d(NOW, Action::Kept, "unpushed commits"),
            d(NOW, Action::Failed, "git said no"),
        ];
        let mut log = Log::default();
        log.add(&ds, PassSummary::of(NOW, false, None, &ds), NOW);
        assert_eq!(log.decisions.len(), 2);
        let c = &log.passes[0].cleaners["worktrees"];
        assert_eq!((c.removed, c.kept, c.failed, c.bytes), (1, 3, 1, 10));
        assert_eq!(c.kept_why["in use"], 2);
        assert_eq!(c.kept_why["unpushed commits"], 1);
    }

    #[test]
    fn report_mode_is_counted_apart_and_shown() {
        let many = Decision {
            count: Some(40),
            ..d(NOW, Action::Removed, "old")
        };
        let ds = [
            many,
            d(NOW, Action::WouldRemove, "old"),
            d(NOW, Action::WouldRemove, "old"),
        ];
        let mut log = Log::default();
        log.add(&ds, PassSummary::of(NOW, false, None, &ds), NOW);
        let c = &log.passes[0].cleaners["worktrees"];
        assert_eq!((c.removed, c.bytes), (40, 10), "nothing it did not do");
        assert_eq!((c.would_remove, c.would_bytes), (2, 20));
        assert_eq!(log.decisions.len(), 1);
        let text = describe(&log).join("\n");
        assert!(text.contains("would remove 2"), "{text}");
        assert!(text.contains("40 entries"), "{text}");
        // A dry run's summary counts what would go as before.
        let dry = PassSummary::of(NOW, true, None, &ds);
        assert_eq!(dry.cleaners["worktrees"].removed, 42);
    }

    #[test]
    fn the_log_is_bounded_by_age_and_count() {
        let mut log = Log::default();
        let old = d(NOW - MAX_AGE_MS - 1, Action::Removed, "x");
        log.add(
            std::slice::from_ref(&old),
            PassSummary::of(old.at, false, None, &[]),
            NOW,
        );
        assert!(log.decisions.is_empty() && log.passes.is_empty(), "too old");
        let many: Vec<Decision> = (0..MAX_DECISIONS as u64 + 5)
            .map(|i| d(NOW - 10_000 + i, Action::Removed, "x"))
            .collect();
        log.add(&many, PassSummary::of(NOW, false, None, &[]), NOW);
        assert_eq!(log.decisions.len(), MAX_DECISIONS);
        assert_eq!(
            log.decisions[0].at,
            NOW - 10_000 + 5,
            "the oldest went first"
        );
    }

    #[test]
    fn a_busy_cleaner_pushes_out_no_other_ones_lines() {
        let mut log = Log::default();
        let removed = d(NOW - 20 * 24 * 3600 * 1000, Action::Removed, "merged");
        let cache = |i: u64| Decision {
            cleaner: "caches".into(),
            ..d(NOW - 10_000 + i, Action::Removed, "cache over 20 GB")
        };
        let mut all = vec![removed.clone()];
        all.extend((0..3 * MAX_DECISIONS as u64).map(cache));
        log.add(&all, PassSummary::of(NOW, false, None, &[]), NOW);
        assert_eq!(log.decisions[0], removed);
        assert_eq!(log.decisions.len(), MAX_DECISIONS + 1);
        let newest = NOW - 10_000 + 3 * MAX_DECISIONS as u64 - 1;
        assert_eq!(log.decisions.last().unwrap().at, newest);
    }

    #[test]
    fn round_trip_through_an_atomic_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = Log::path(tmp.path());
        let ds = [d(NOW, Action::Trashed, "finished 7d ago")];
        Log::append(
            &path,
            &ds,
            PassSummary::of(NOW, false, Some("removed"), &ds),
            NOW,
        )
        .unwrap();
        Log::append(
            &path,
            &[],
            PassSummary::of(NOW + 1, true, None, &[]),
            NOW + 1,
        )
        .unwrap();
        let log = Log::load(&path);
        assert_eq!(log.version, 1);
        assert_eq!(log.decisions, ds);
        assert_eq!(log.passes.len(), 2);
        assert_eq!(log.passes[0].event.as_deref(), Some("removed"));
        assert_eq!(log.freed_since(NOW - 1), 10);
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(describe(&log)[0].contains("trashed"));
        // A damaged or unknown log reads as empty; an unknown action decodes.
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(Log::load(&path), Log::default());
        let v: Decision =
            serde_json::from_str(r#"{"at":1,"cleaner":"x","target":"y","action":"future-thing"}"#)
                .unwrap();
        assert_eq!(v.action, Action::Unknown);
    }
}
