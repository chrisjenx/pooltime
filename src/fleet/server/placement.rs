//! Which machine takes a new session: the online one that has the repo and the lowest load score.

use crate::fleet::proto::{capability, ActivityKind, MachineReport, SessionState};

/// Sessions a machine takes before it counts as full, when its agent does not say.
pub const DEFAULT_MAX_SESSIONS: u32 = 8;

/// Free disk below which a machine only takes sessions when every candidate is that low: this
/// much, or `LOW_DISK_FRACTION` of the volume when that is more.
pub const LOW_DISK_BYTES: u64 = 10 << 30;
pub const LOW_DISK_FRACTION: f64 = 0.05;
/// Free fraction of the disk under which the score rises, up to `DISK_PENALTY_MAX` when full.
const DISK_PENALTY_BELOW: f64 = 0.2;
const DISK_PENALTY_MAX: f64 = 1.0;

pub struct Candidate<'a> {
    pub name: &'a str,
    pub report: &'a MachineReport,
    pub online: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PlacementError {
    UnknownMachine(String),
    Offline(String),
    NoRepo {
        machine: Option<String>,
        repo: String,
    },
    NoCapability(String),
    NoCandidate {
        repo: String,
    },
}

impl std::fmt::Display for PlacementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlacementError::UnknownMachine(m) => write!(f, "no machine named {m}"),
            PlacementError::Offline(m) => write!(f, "machine {m} is offline"),
            PlacementError::NoRepo {
                machine: Some(m),
                repo,
            } => write!(f, "machine {m} does not have repo {repo}"),
            PlacementError::NoRepo {
                machine: None,
                repo,
            } => {
                write!(f, "no machine has repo {repo}")
            }
            PlacementError::NoCapability(m) => {
                write!(
                    f,
                    "machine {m} cannot start sessions (its agent is too old)"
                )
            }
            PlacementError::NoCandidate { repo } => {
                write!(f, "no online machine with repo {repo} can take a session")
            }
        }
    }
}

/// Lower is better: session fill, CPU load per core, memory pressure, swap and a low disk, plus
/// whatever the machine's custom probe reports.
pub fn score(r: &MachineReport) -> f64 {
    let active = r
        .sessions
        .iter()
        .filter(|s| matches!(s.state, SessionState::Working | SessionState::Blocked))
        // Parked sessions (idle, waiting on a wake-up) take no CPU.
        .filter(|s| {
            !s.activity
                .as_ref()
                .is_some_and(|a| matches!(a.kind, ActivityKind::Idle | ActivityKind::Scheduled))
        })
        .count() as f64;
    let l = &r.load;
    let full = f64::from(r.max_sessions.unwrap_or(DEFAULT_MAX_SESSIONS).max(1));
    active / full
        + l.load1.unwrap_or(0.0) / f64::from(l.cores.max(1))
        + (1.0 - l.mem_free.unwrap_or(1.0)) * 2.0
        + if l.swap_used_mb.unwrap_or(0.0) > 0.0 {
            1.0
        } else {
            0.0
        }
        + l.custom.unwrap_or(0.0)
        + disk_penalty(r)
}

fn disk_free_fraction(r: &MachineReport) -> Option<f64> {
    let res = &r.resources;
    let (free, total) = (res.disk_free_bytes?, res.disk_total_bytes?);
    (total > 0).then(|| (free as f64 / total as f64).clamp(0.0, 1.0))
}

fn disk_penalty(r: &MachineReport) -> f64 {
    disk_free_fraction(r).map_or(0.0, |f| {
        ((DISK_PENALTY_BELOW - f).max(0.0) / DISK_PENALTY_BELOW) * DISK_PENALTY_MAX
    })
}

/// Known free disk under `max(LOW_DISK_BYTES, LOW_DISK_FRACTION of the volume)`.
pub fn low_disk(r: &MachineReport) -> bool {
    let Some(free) = r.resources.disk_free_bytes else {
        return false;
    };
    let floor = r
        .resources
        .disk_total_bytes
        .map_or(0, |t| (t as f64 * LOW_DISK_FRACTION) as u64)
        .max(LOW_DISK_BYTES);
    free < floor
}

/// `repo` is a repo's name on that machine or its GitHub project (`owner/repo`).
fn has_repo(r: &MachineReport, repo: &str) -> bool {
    repo_name(r, repo).is_some()
}

/// The machine's own name for `repo` (a name or a GitHub project).
pub fn repo_name<'a>(r: &'a MachineReport, repo: &str) -> Option<&'a str> {
    r.repos
        .iter()
        .find(|x| x.name == repo)
        .or_else(|| r.repos.iter().find(|x| x.project.as_deref() == Some(repo)))
        .map(|x| x.name.as_str())
}

fn can_dispatch(r: &MachineReport) -> bool {
    r.capabilities.iter().any(|c| c == capability::DISPATCH)
}

/// Pick the machine for `repo`. `requested` forces a machine (it must still qualify); equal
/// scores rotate with `round_robin` (a counter the caller bumps per placement).
pub fn choose(
    candidates: &[Candidate<'_>],
    repo: &str,
    requested: Option<&str>,
    round_robin: usize,
) -> Result<String, PlacementError> {
    if let Some(name) = requested {
        let c = candidates
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| PlacementError::UnknownMachine(name.into()))?;
        if !c.online {
            return Err(PlacementError::Offline(name.into()));
        }
        if !has_repo(c.report, repo) {
            return Err(PlacementError::NoRepo {
                machine: Some(name.into()),
                repo: repo.into(),
            });
        }
        if !can_dispatch(c.report) {
            return Err(PlacementError::NoCapability(name.into()));
        }
        return Ok(name.into());
    }
    let with_repo: Vec<&Candidate<'_>> = candidates
        .iter()
        .filter(|c| c.online && has_repo(c.report, repo))
        .collect();
    if with_repo.is_empty() {
        let any = candidates.iter().any(|c| has_repo(c.report, repo));
        return Err(if any {
            PlacementError::NoCandidate { repo: repo.into() }
        } else {
            PlacementError::NoRepo {
                machine: None,
                repo: repo.into(),
            }
        });
    }
    let mut able: Vec<&Candidate<'_>> = with_repo
        .into_iter()
        .filter(|c| can_dispatch(c.report))
        .collect();
    if able.is_empty() {
        return Err(PlacementError::NoCandidate { repo: repo.into() });
    }
    // A machine short of disk only takes the session when every machine is.
    if able.iter().any(|c| !low_disk(c.report)) {
        able.retain(|c| !low_disk(c.report));
    }
    // A non-finite score (bad probe output) ranks worst but stays a candidate.
    let mut scored: Vec<(f64, &str)> = able
        .iter()
        .map(|c| {
            let s = score(c.report);
            (if s.is_finite() { s } else { f64::MAX }, c.name)
        })
        .collect();
    let best = scored.iter().map(|s| s.0).fold(f64::INFINITY, f64::min);
    scored.retain(|s| s.0 - best < 1e-9);
    scored.sort_by(|a, b| a.1.cmp(b.1));
    Ok(scored[round_robin % scored.len()].1.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::proto::{Load, Repo, SessionInfo};

    fn report(repos: &[&str], caps: &[&str]) -> MachineReport {
        MachineReport {
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            repos: repos
                .iter()
                .map(|n| Repo {
                    name: n.to_string(),
                    path: format!("/r/{n}"),
                    project: Some(format!("acme/{n}")),
                })
                .collect(),
            load: Load {
                cores: 4,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn working(n: usize) -> Vec<SessionInfo> {
        (0..n)
            .map(|i| SessionInfo {
                session_id: format!("s{i}"),
                state: SessionState::Working,
                ..Default::default()
            })
            .collect()
    }

    fn pick(
        machines: &[(&str, &MachineReport, bool)],
        repo: &str,
        requested: Option<&str>,
        rr: usize,
    ) -> Result<String, PlacementError> {
        let c: Vec<Candidate<'_>> = machines
            .iter()
            .map(|(name, report, online)| Candidate {
                name,
                report,
                online: *online,
            })
            .collect();
        choose(&c, repo, requested, rr)
    }

    #[test]
    fn score_adds_each_pressure_term() {
        let mut r = report(&[], &[]);
        assert_eq!(score(&r), 0.0);
        r.sessions = working(4);
        r.load.load1 = Some(2.0);
        r.load.mem_free = Some(0.75);
        r.load.swap_used_mb = Some(10.0);
        r.load.custom = Some(0.25);
        let expected = 0.5 + 0.5 + 0.5 + 1.0 + 0.25;
        assert!((score(&r) - expected).abs() < 1e-9);
    }

    #[test]
    fn session_fill_is_against_the_machines_own_max() {
        let mut r = report(&[], &[]);
        r.sessions = working(4);
        assert_eq!(score(&r), 0.5);
        r.max_sessions = Some(2);
        assert_eq!(score(&r), 2.0);
        r.max_sessions = Some(0);
        assert_eq!(score(&r), 4.0);
    }

    #[test]
    fn idle_and_scheduled_sessions_do_not_count() {
        use crate::fleet::proto::Activity;
        let mut r = report(&[], &[]);
        r.sessions = working(4);
        for (s, kind) in r.sessions.iter_mut().zip([
            ActivityKind::Idle,
            ActivityKind::Scheduled,
            ActivityKind::Background,
        ]) {
            s.activity = Some(Activity {
                kind,
                ..Activity::default()
            });
        }
        assert_eq!(score(&r), 0.25);
    }

    #[test]
    fn finished_sessions_do_not_count_and_zero_cores_do_not_divide_by_zero() {
        let mut r = report(&[], &[]);
        r.load.cores = 0;
        r.load.load1 = Some(2.0);
        r.sessions = vec![SessionInfo {
            state: SessionState::Done,
            ..Default::default()
        }];
        assert_eq!(score(&r), 2.0);
    }

    #[test]
    fn lowest_score_wins() {
        let mut busy = report(&["app"], &["dispatch"]);
        busy.sessions = working(6);
        let idle = report(&["app"], &["dispatch"]);
        assert_eq!(
            pick(&[("a", &busy, true), ("b", &idle, true)], "app", None, 0).unwrap(),
            "b"
        );
    }

    #[test]
    fn non_finite_scores_rank_worst_and_never_panic() {
        let mut nan = report(&["app"], &["dispatch"]);
        nan.load.custom = Some(f64::NAN);
        let mut inf = report(&["app"], &["dispatch"]);
        inf.load.custom = Some(f64::INFINITY);
        let idle = report(&["app"], &["dispatch"]);
        let all_bad = [("a", &nan, true), ("b", &inf, true)];
        assert_eq!(pick(&all_bad, "app", None, 0).unwrap(), "a");
        assert_eq!(pick(&all_bad, "app", None, 1).unwrap(), "b");
        let mixed = [("a", &nan, true), ("b", &idle, true)];
        assert_eq!(pick(&mixed, "app", None, 0).unwrap(), "b");
    }

    #[test]
    fn ties_rotate_by_name() {
        let r = report(&["app"], &["dispatch"]);
        let m = [("b", &r, true), ("a", &r, true)];
        assert_eq!(pick(&m, "app", None, 0).unwrap(), "a");
        assert_eq!(pick(&m, "app", None, 1).unwrap(), "b");
        assert_eq!(pick(&m, "app", None, 2).unwrap(), "a");
    }

    #[test]
    fn needs_the_repo_online_and_the_capability() {
        let ok = report(&["app"], &["dispatch"]);
        let other = report(&["lib"], &["dispatch"]);
        let old = report(&["app"], &[]);
        assert_eq!(
            pick(&[("ok", &ok, false), ("o", &other, true)], "app", None, 0),
            Err(PlacementError::NoCandidate { repo: "app".into() })
        );
        assert_eq!(
            pick(&[("o", &other, true)], "app", None, 0),
            Err(PlacementError::NoRepo {
                machine: None,
                repo: "app".into()
            })
        );
        assert_eq!(
            pick(&[("old", &old, true), ("ok", &ok, true)], "app", None, 0).unwrap(),
            "ok"
        );
    }

    fn with_disk(mut r: MachineReport, free_gib: u64, total_gib: u64) -> MachineReport {
        r.resources.disk_free_bytes = Some(free_gib << 30);
        r.resources.disk_total_bytes = Some(total_gib << 30);
        r
    }

    #[test]
    fn low_disk_floor_is_ten_gib_or_five_percent() {
        let r = report(&[], &[]);
        assert!(!low_disk(&r), "unknown disk is not low");
        assert!(low_disk(&with_disk(r.clone(), 9, 100)));
        assert!(!low_disk(&with_disk(r.clone(), 11, 100)));
        // 5% of 1000 GiB = 50 GiB beats the 10 GiB floor.
        assert!(low_disk(&with_disk(r.clone(), 40, 1000)));
        assert!(!low_disk(&with_disk(r.clone(), 60, 1000)));
        let mut free_only = r;
        free_only.resources.disk_free_bytes = Some(5 << 30);
        assert!(
            low_disk(&free_only),
            "the 10 GiB floor applies without a total"
        );
    }

    #[test]
    fn disk_penalty_starts_below_twenty_percent_free() {
        let r = report(&[], &[]);
        assert_eq!(score(&with_disk(r.clone(), 50, 100)), 0.0);
        assert_eq!(score(&with_disk(r.clone(), 20, 100)), 0.0);
        assert!((score(&with_disk(r.clone(), 10, 100)) - 0.5).abs() < 1e-9);
        assert!((score(&with_disk(r, 0, 100)) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_machine_short_of_disk_is_skipped_unless_all_are() {
        let mut idle_full = with_disk(report(&["app"], &["dispatch"]), 5, 500);
        idle_full.sessions = vec![];
        let mut busy_roomy = with_disk(report(&["app"], &["dispatch"]), 300, 500);
        busy_roomy.sessions = working(6);
        assert_eq!(
            pick(
                &[("full", &idle_full, true), ("roomy", &busy_roomy, true)],
                "app",
                None,
                0
            )
            .unwrap(),
            "roomy"
        );
        let fuller = with_disk(report(&["app"], &["dispatch"]), 1, 500);
        assert_eq!(
            pick(
                &[("full", &idle_full, true), ("fuller", &fuller, true)],
                "app",
                None,
                0
            )
            .unwrap(),
            "full",
            "all short: the least bad wins"
        );
        assert_eq!(
            pick(
                &[("full", &idle_full, true), ("roomy", &busy_roomy, true)],
                "app",
                Some("full"),
                0
            )
            .unwrap(),
            "full",
            "a requested machine is not second-guessed"
        );
    }

    #[test]
    fn requested_machine_must_still_qualify() {
        let ok = report(&["app"], &["dispatch"]);
        let other = report(&["lib"], &["dispatch"]);
        let old = report(&["app"], &[]);
        let m = [
            ("ok", &ok, true),
            ("off", &ok, false),
            ("other", &other, true),
            ("old", &old, true),
        ];
        assert_eq!(pick(&m, "app", Some("ok"), 0).unwrap(), "ok");
        assert_eq!(
            pick(&m, "app", Some("off"), 0),
            Err(PlacementError::Offline("off".into()))
        );
        assert!(matches!(
            pick(&m, "app", Some("other"), 0),
            Err(PlacementError::NoRepo { .. })
        ));
        assert_eq!(
            pick(&m, "app", Some("old"), 0),
            Err(PlacementError::NoCapability("old".into()))
        );
        assert_eq!(
            pick(&m, "app", Some("zzz"), 0),
            Err(PlacementError::UnknownMachine("zzz".into()))
        );
    }
}
