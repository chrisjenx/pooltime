//! Cleaners: each plans (read-only; every candidate says why it would go or stay) and applies
//! one candidate at a time (re-checking liveness right before the irreversible step). The
//! registry runs them in order under their configured mode and turns everything into
//! [`Decision`]s for the log.
//!
//! The worktree, build-output and cache cleaners still run through [`super::run_pass`] (the
//! code they had, which honours the same modes); the cleaners added since implement
//! [`Cleaner`].

use std::path::PathBuf;
use std::time::SystemTime;

use super::live::Snapshot;
use super::log::{Action, Decision};
use crate::fleet::agent::config::CleanupMode;

/// Every cleaner id, in the order a pass runs them (for `off` / `report_only` in `agent.toml`).
pub const IDS: [&str; 7] = [
    "worktrees",
    "build-output",
    "caches",
    "session-folders",
    super::temp::ID,
    super::conversations::ID,
    super::processes::ID,
];

/// How short of disk the machine is; only `Normal` until disk tiers land.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tier {
    #[default]
    Normal,
    Low,
    Critical,
}

impl Tier {
    pub fn as_str(self) -> &'static str {
        match self {
            Tier::Normal => "normal",
            Tier::Low => "low",
            Tier::Critical => "critical",
        }
    }
}

/// What one pass knows and may do.
pub struct Pass<'a> {
    pub now: SystemTime,
    pub dry_run: bool,
    pub tier: Tier,
    /// The machine as sampled at the start of the pass.
    pub snapshot: &'a Snapshot,
    /// Samples the machine again (right before a delete).
    pub fresh: &'a dyn Fn() -> Snapshot,
}

/// Something a cleaner would delete, or keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub target: PathBuf,
    pub bytes: Option<u64>,
    /// Why it goes (when `keep` is empty).
    pub why: Vec<String>,
    /// Why it stays; empty when it goes.
    pub keep: Vec<String>,
    /// What applying it does: [`Action::Removed`] or [`Action::Trashed`].
    pub action: Action,
}

/// What applying a candidate came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Done; the bytes it freed.
    Done(u64),
    /// A last look found a reason to keep it.
    Kept(Vec<String>),
    Failed(String),
}

pub trait Cleaner {
    fn id(&self) -> &'static str;
    /// Read-only: what it would do and why, for every target it looked at.
    fn plan(&self, cx: &Pass<'_>) -> Vec<Candidate>;
    /// Re-check, then do it.
    fn apply(&self, cx: &Pass<'_>, c: &Candidate) -> Outcome;
    /// [`Cleaner::apply`] for all that go, one outcome each in order: a cleaner with thousands
    /// of targets samples the machine once for many.
    fn apply_all(&self, cx: &Pass<'_>, go: &[&Candidate]) -> Vec<Outcome> {
        go.iter().map(|c| self.apply(cx, c)).collect()
    }
}

/// Run `cleaner` as `mode` says: off does nothing; report and dry runs only plan.
pub fn run(cleaner: &dyn Cleaner, cx: &Pass<'_>, mode: CleanupMode) -> Vec<Decision> {
    if mode == CleanupMode::Off {
        return Vec::new();
    }
    let plan = cleaner.plan(cx);
    let mut outcomes = if cx.dry_run || mode == CleanupMode::Report {
        Vec::new()
    } else {
        let go: Vec<&Candidate> = plan.iter().filter(|c| c.keep.is_empty()).collect();
        cleaner.apply_all(cx, &go)
    }
    .into_iter();
    let mut out = Vec::new();
    for c in &plan {
        let decision = |action, why: Vec<String>, bytes| Decision {
            at: crate::util::now_ms(),
            cleaner: cleaner.id().into(),
            target: c.target.to_string_lossy().into_owned(),
            bytes,
            count: None,
            action,
            why,
        };
        if !c.keep.is_empty() {
            out.push(decision(Action::Kept, c.keep.clone(), c.bytes));
            continue;
        }
        if cx.dry_run || mode == CleanupMode::Report {
            out.push(decision(Action::WouldRemove, c.why.clone(), c.bytes));
            continue;
        }
        let outcome = outcomes
            .next()
            .unwrap_or_else(|| Outcome::Failed("nothing came of it".into()));
        match outcome {
            Outcome::Done(bytes) => {
                tracing::info!(
                    cleaner = cleaner.id(),
                    path = %c.target.display(),
                    bytes,
                    why = %c.why.join(", "),
                    "cleanup"
                );
                out.push(decision(c.action, c.why.clone(), Some(bytes)));
            }
            Outcome::Kept(why) => out.push(decision(Action::Kept, why, c.bytes)),
            Outcome::Failed(e) => {
                let mut why = c.why.clone();
                why.push(e);
                out.push(decision(Action::Failed, why, c.bytes));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct Fake {
        applied: Cell<usize>,
    }

    impl Cleaner for Fake {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn plan(&self, _: &Pass<'_>) -> Vec<Candidate> {
            let c = |t: &str, keep: &[&str]| Candidate {
                target: t.into(),
                bytes: Some(5),
                why: vec!["old".into()],
                keep: keep.iter().map(|k| (*k).to_owned()).collect(),
                action: Action::Removed,
            };
            vec![c("/a", &[]), c("/b", &["in use"])]
        }
        fn apply(&self, _: &Pass<'_>, _: &Candidate) -> Outcome {
            self.applied.set(self.applied.get() + 1);
            Outcome::Done(5)
        }
    }

    #[test]
    fn report_mode_and_dry_runs_delete_nothing_and_off_skips() {
        let snap = Snapshot::default();
        let fresh = Snapshot::default;
        let cx = |dry_run| Pass {
            now: SystemTime::now(),
            dry_run,
            tier: Tier::Normal,
            snapshot: &snap,
            fresh: &fresh,
        };
        let f = Fake {
            applied: Cell::new(0),
        };
        let ds = run(&f, &cx(false), CleanupMode::Report);
        assert_eq!(f.applied.get(), 0);
        assert_eq!(ds[0].action, Action::WouldRemove);
        assert_eq!(ds[1].action, Action::Kept);
        let ds = run(&f, &cx(true), CleanupMode::On);
        assert_eq!(f.applied.get(), 0);
        assert_eq!(ds[0].action, Action::WouldRemove);
        assert!(run(&f, &cx(false), CleanupMode::Off).is_empty());
        assert_eq!(f.applied.get(), 0);
        let ds = run(&f, &cx(false), CleanupMode::On);
        assert_eq!(
            f.applied.get(),
            1,
            "only the candidate with no reason to stay"
        );
        assert_eq!(ds[0].action, Action::Removed);
        assert_eq!(ds[0].bytes, Some(5));
    }
}
