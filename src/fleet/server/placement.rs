//! Which machine takes a new session. Each project has a weight (heavy 3, medium 2, light 1);
//! each machine a capacity in those units and a role (`heavy`, or `light` for one that doesn't
//! build). A
//! machine's busy weight is the weight of all its working sessions, its placements not reported
//! yet, and the new one; the lowest score (busy weight / capacity plus the live load) wins,
//! after the pressure and role rules. Pure: a function of the reports and the weights.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::fleet::proto::{
    capability, effective_location, placement_rule, valid_github_project, ActivityKind,
    MachineLocation, MachineReport, MachineRole, Placement, SessionInfo, SessionState, StartOn,
};

/// Capacity of a machine whose agent says neither `capacity` nor `max_sessions`.
pub const DEFAULT_MAX_SESSIONS: u32 = 8;

/// Project weights by repo name or GitHub project (`[fleet.weights]`).
pub type Weights = BTreeMap<String, f64>;

pub const HEAVY: f64 = 3.0;
pub const MEDIUM: f64 = 2.0;
pub const LIGHT: f64 = 1.0;

/// Score taken off a light machine with room for a light project.
const LIGHT_MACHINE_BONUS: f64 = 0.5;
/// Score added to a machine that has to clone the repo first: under what one medium session adds
/// to a mini, so it only settles near ties.
const CLONE_TERM: f64 = 0.1;
/// Used swap alone: macOS keeps it allocated long after memory pressure ends.
const SWAP_TERM: f64 = 0.25;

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
    /// Weight of sessions placed here lately that its reports don't list yet.
    pub pending: f64,
}

/// Where a session was asked to go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// Any machine: the rules pick.
    Auto,
    /// This machine, used as is when it qualifies.
    Machine(&'a str),
    /// The rules pick among the machines at this location (`@remote` / `@local`).
    Location(MachineLocation),
    /// The rules pick at this location while a machine there can take it, else among them all
    /// (the fleet's default, `[fleet] start_on`).
    Prefer(MachineLocation),
}

/// The target a request's `machine` names: `@remote` or `@local` (any case) is a location,
/// anything else a machine name, none automatic.
pub fn parse_target(s: Option<&str>) -> Target<'_> {
    match s {
        None => Target::Auto,
        Some(m) if m.eq_ignore_ascii_case("@remote") => Target::Location(MachineLocation::Remote),
        Some(m) if m.eq_ignore_ascii_case("@local") => Target::Location(MachineLocation::Local),
        Some(m) => Target::Machine(m),
    }
}

/// Where a session that names no machine goes under `on`, in a fleet whose machines (offline
/// ones too) are at `known`. A preference needs machines at both locations: with all of them at
/// one there is nothing to prefer, and nothing to say about it.
pub fn default_target(
    on: StartOn,
    known: impl IntoIterator<Item = MachineLocation>,
) -> Target<'static> {
    let (mut local, mut remote) = (false, false);
    for l in known {
        match l {
            MachineLocation::Local => local = true,
            MachineLocation::Remote => remote = true,
        }
    }
    match on.location() {
        Some(l) if local && remote => Target::Prefer(l),
        _ => Target::Auto,
    }
}

/// What a session will do, which decides whether a light machine is for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Work {
    /// Nobody said: as its project's weight says.
    #[default]
    ByProject,
    /// Little (an automated session, an assistant): for a light machine, whatever its project.
    Light,
    /// It builds or runs tests: for a building machine, however light its project.
    Build,
}

/// What to place.
pub struct Request<'a> {
    /// A repo name or GitHub project.
    pub repo: &'a str,
    /// Where it was asked to go.
    pub requested: Target<'a>,
    pub weights: &'a Weights,
    pub work: Work,
    /// Whether a session that runs is a light one ([`Work::Light`]).
    pub is_light: &'a dyn Fn(&SessionInfo) -> bool,
    /// Equal scores rotate with this (a counter the caller bumps per placement).
    pub round_robin: usize,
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
    /// No online machine at the location asked for can take it.
    NoLocation {
        location: MachineLocation,
    },
    /// Machines at the location are online, but none has the repo or can clone it.
    NoLocationRepo {
        location: MachineLocation,
        repo: String,
    },
}

/// What [`Request::repo`] is for a session with no project ([`crate::fleet::proto::Command::Dispatch`]'s
/// `folder`): any machine whose agent makes such folders "has" it. No repo name starts with `@`.
pub const FOLDER: &str = "@home";

impl std::fmt::Display for PlacementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlacementError::NoRepo {
                machine: Some(m),
                repo,
            } if repo == FOLDER => write!(
                f,
                "machine {m} cannot start a session without a project (its agent is too old)"
            ),
            PlacementError::NoRepo {
                machine: None,
                repo,
            }
            | PlacementError::NoCandidate { repo }
            | PlacementError::NoLocationRepo { repo, .. }
                if repo == FOLDER =>
            {
                write!(f, "no online machine can start a session without a project")
            }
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
            PlacementError::NoLocationRepo { location, repo } => {
                write!(
                    f,
                    "no online {} machine has repo {repo} or can clone it",
                    location.as_str()
                )
            }
            PlacementError::NoLocation { location } => {
                write!(
                    f,
                    "no online {} machine can take this session",
                    location.as_str()
                )
            }
        }
    }
}

/// The class name of a weight: `heavy` (3 or more), `light` (1 or less), else `medium`.
pub fn class_name(w: f64) -> &'static str {
    if w >= HEAVY {
        "heavy"
    } else if w <= LIGHT {
        "light"
    } else {
        "medium"
    }
}

/// The weight `keys` (repo names or GitHub projects) have, the first that has one; medium
/// otherwise.
fn weight_by_keys<'k>(weights: &Weights, keys: impl IntoIterator<Item = &'k str>) -> f64 {
    keys.into_iter()
        .find_map(|k| weights.get(k).copied())
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(MEDIUM)
}

/// The weight of a new session in `repo` (a name or a GitHub project) placed among
/// `candidates`: by the name or the project, as any machine knows the repo.
pub fn repo_weight(weights: &Weights, candidates: &[Candidate<'_>], repo: &str) -> f64 {
    let mut keys = vec![repo];
    for c in candidates {
        for r in c.report.repos.iter().filter(|r| r.is(repo)) {
            keys.push(&r.name);
            keys.extend(r.project.as_deref());
        }
    }
    weight_by_keys(weights, keys)
}

/// The project a session belongs to on its machine, as weight keys: its `project`
/// (`owner/repo[/sub]`, then `owner/repo`), then the repo whose folder holds its cwd or start
/// folder (its name and GitHub project).
pub fn session_keys<'a>(r: &'a MachineReport, s: &'a SessionInfo) -> Vec<&'a str> {
    let mut keys = Vec::new();
    if !s.project.is_empty() {
        keys.push(s.project.as_str());
    }
    // `owner/repo/sub` is also `owner/repo` (not a `~/…` folder project).
    if !s.project.is_empty() && !s.project.starts_with(['~', '/']) {
        let mut parts = s.project.match_indices('/');
        if let (Some(_), Some((i, _))) = (parts.next(), parts.next()) {
            keys.push(&s.project[..i]);
        }
    }
    // The repo with that GitHub project, by its name too.
    if let Some(x) = r
        .repos
        .iter()
        .find(|x| x.project.as_deref().is_some_and(|p| keys.contains(&p)))
    {
        keys.push(&x.name);
    }
    let inside = |dir: &str, repo: &str| {
        !dir.is_empty()
            && !repo.is_empty()
            && std::path::Path::new(dir).starts_with(std::path::Path::new(repo))
    };
    let repo = r
        .repos
        .iter()
        .filter(|x| inside(&s.cwd, &x.path) || inside(&s.project_dir, &x.path))
        .max_by_key(|x| x.path.len());
    if let Some(x) = repo {
        keys.push(&x.name);
        keys.extend(x.project.as_deref());
    }
    keys
}

/// The repo a session works in, as the key machines know it by: the GitHub project of the repo
/// holding its folder on `source` (else that repo's name), else its own `owner/repo`.
pub fn session_repo(source: &MachineReport, s: &SessionInfo) -> Option<String> {
    let keys = session_keys(source, s);
    keys.iter()
        .find(|k| valid_github_project(k))
        .or_else(|| keys.iter().find(|k| repo_name(source, k).is_some()))
        .map(|k| (*k).to_owned())
}

/// A session's weight on its machine (medium when its project has none); `light`: it is a light
/// one ([`Work::Light`]).
pub fn session_weight(weights: &Weights, r: &MachineReport, s: &SessionInfo, light: bool) -> f64 {
    weight_on(r, weight_by_keys(weights, session_keys(r, s)), light)
}

/// What a session of a project of weight `project` costs `r`. A light one costs a light machine
/// little: it doesn't build there. Elsewhere it may, so there it costs what its project does.
fn weight_on(r: &MachineReport, project: f64, light: bool) -> f64 {
    if light && role(r) == MachineRole::Light {
        project.min(LIGHT)
    } else {
        project
    }
}

/// Working or blocked, and not parked (idle, waiting on a wake-up): it uses the machine.
pub fn is_active(s: &SessionInfo) -> bool {
    matches!(s.state, SessionState::Working | SessionState::Blocked)
        && !s
            .activity
            .as_ref()
            .is_some_and(|a| matches!(a.kind, ActivityKind::Idle | ActivityKind::Scheduled))
}

/// The weight of every active session on the machine, whoever started it.
pub fn active_weight(
    weights: &Weights,
    r: &MachineReport,
    is_light: &dyn Fn(&SessionInfo) -> bool,
) -> f64 {
    r.sessions
        .iter()
        .filter(|s| is_active(s))
        .map(|s| session_weight(weights, r, s, is_light(s)))
        .sum()
}

/// The machine's capacity in weight units: its `capacity`, else its `max_sessions` (older
/// agents), else the default; at least 1.
pub fn capacity(r: &MachineReport) -> f64 {
    f64::from(
        r.capacity
            .or(r.max_sessions)
            .unwrap_or(DEFAULT_MAX_SESSIONS)
            .max(1),
    )
}

pub fn role(r: &MachineReport) -> MachineRole {
    r.role.unwrap_or_default()
}

/// The machine reports memory pressure now.
pub fn under_pressure(r: &MachineReport) -> bool {
    r.load.mem_pressure == Some(true)
}

/// The live part of the score: CPU load per core, memory used, used swap (small: it lingers),
/// the custom probe and a low disk.
pub fn live_score(r: &MachineReport) -> f64 {
    let l = &r.load;
    l.load1.unwrap_or(0.0) / f64::from(l.cores.max(1))
        + (1.0 - l.mem_free.unwrap_or(1.0)) * 2.0
        + if l.swap_used_mb.unwrap_or(0.0) > 0.0 {
            SWAP_TERM
        } else {
            0.0
        }
        + l.custom.unwrap_or(0.0)
        + disk_penalty(r)
}

/// Lower is better: `busy` (weight units, the new session included) against the capacity, plus
/// the live load.
pub fn score(r: &MachineReport, busy: f64) -> f64 {
    busy / capacity(r) + live_score(r)
}

/// One machine as the rules see it.
struct Scored<'a> {
    c: &'a Candidate<'a>,
    busy: f64,
    room: bool,
    score: f64,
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
    r.resources
        .disk_free_bytes
        .is_some_and(|free| low_disk_bytes(free, r.resources.disk_total_bytes))
}

/// `free` bytes is under `max(LOW_DISK_BYTES, LOW_DISK_FRACTION of total)`: the floor under
/// which placement avoids a machine and its agent cleans up at once.
pub fn low_disk_bytes(free: u64, total: Option<u64>) -> bool {
    let floor = total
        .map_or(0, |t| (t as f64 * LOW_DISK_FRACTION) as u64)
        .max(LOW_DISK_BYTES);
    free < floor
}

/// `repo` is a repo's name on that machine or its GitHub project (`owner/repo`).
pub fn has_repo(r: &MachineReport, repo: &str) -> bool {
    if repo == FOLDER {
        return r.capabilities.iter().any(|c| c == capability::HOME_FOLDER);
    }
    repo_name(r, repo).is_some()
}

/// The machine's own name for `repo` (a name or a GitHub project).
pub fn repo_name<'a>(r: &'a MachineReport, repo: &str) -> Option<&'a str> {
    r.repos
        .iter()
        .find(|x| x.name == repo)
        .or_else(|| r.repos.iter().find(|x| x.is(repo)))
        .map(|x| x.name.as_str())
}

fn can_clone(r: &MachineReport) -> bool {
    r.capabilities.iter().any(|c| c == capability::CLONE)
}

/// The GitHub project a machine without `repo` clones: the one any machine's copy of it (by
/// name or project) comes from, else `repo` itself when it is an `owner/repo`.
pub fn clone_source(candidates: &[Candidate<'_>], repo: &str) -> Option<String> {
    candidates
        .iter()
        .flat_map(|c| &c.report.repos)
        .filter(|r| r.is(repo))
        .find_map(|r| r.project.clone())
        .or_else(|| valid_github_project(repo).then(|| repo.to_owned()))
        .filter(|p| valid_github_project(p))
}

fn can_dispatch(r: &MachineReport) -> bool {
    r.capabilities.iter().any(|c| c == capability::DISPATCH)
}

fn fmt_units(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    }
}

/// The placement of a session of weight `weight` in `repo` on `c`, decided by `rule`.
fn explain(
    c: &Candidate<'_>,
    repo: &str,
    rule: &str,
    weight: f64,
    busy: f64,
    all: bool,
) -> Placement {
    let r = c.report;
    let l = &r.load;
    let cap = capacity(r);
    let mem_free_bytes = l
        .mem_free
        .zip(r.resources.mem_total_bytes)
        .map(|(f, t)| (f.clamp(0.0, 1.0) * t as f64) as u64);
    let pressure = under_pressure(r);
    let location_what;
    let what = match rule {
        placement_rule::REQUESTED => "asked for",
        placement_rule::LOCATION => {
            location_what = format!(
                "least loaded {} machine",
                effective_location(c.report).as_str()
            );
            &location_what
        }
        placement_rule::LOCATION_FALLBACK => {
            // It only lands on the other location's machine.
            location_what = format!(
                "no {} machine can take it",
                match effective_location(c.report) {
                    MachineLocation::Local => MachineLocation::Remote,
                    MachineLocation::Remote => MachineLocation::Local,
                }
                .as_str()
            );
            &location_what
        }
        placement_rule::ONLY_CHOICE => "the only machine that can take it",
        placement_rule::KEPT_OFF_LIGHT => "kept off the light machines",
        placement_rule::LIGHT_PREFERRED => "light session on a light machine",
        placement_rule::ALL_BUSY => "all busy: least bad",
        placement_rule::ALL_UNDER_PRESSURE => "all short of memory: least bad",
        _ => "least loaded",
    };
    let mut parts = vec![
        format!("{}: {what}", c.name),
        format!("busy {}/{}", fmt_units(busy), fmt_units(cap)),
    ];
    if let Some(l1) = l.load1 {
        parts.push(format!("load {l1:.1}/{}", l.cores));
    }
    if let Some(b) = mem_free_bytes {
        parts.push(format!("{} free", crate::util::human_bytes(b, true)));
    }
    if let Some(sw) = l.swap_used_mb.filter(|s| *s > 0.0) {
        parts.push(format!(
            "swap {}",
            crate::util::human_bytes((sw * 1_048_576.0) as u64, true)
        ));
    }
    if pressure {
        parts.push("memory pressure".into());
    }
    if !has_repo(r, repo) {
        parts.push("clones the repo first".into());
    }
    let over = busy > cap + 1e-9;
    let warning = match (over, pressure) {
        (false, false) => None,
        _ => {
            let mut why = Vec::new();
            if over {
                why.push(format!(
                    "over capacity (busy {}/{})",
                    fmt_units(busy),
                    fmt_units(cap)
                ));
            }
            if pressure {
                why.push("short of memory".to_owned());
            }
            let tail = if rule == placement_rule::REQUESTED {
                "started there as asked"
            } else if all {
                "every machine is; started on the least bad"
            } else {
                "started anyway"
            };
            Some(format!("{} is {}: {tail}", c.name, why.join(" and ")))
        }
    };
    Placement {
        machine: c.name.to_owned(),
        rule: rule.to_owned(),
        summary: parts.join(" · "),
        warning,
        weight,
        busy,
        capacity: cap,
        load1: l.load1,
        cores: l.cores,
        mem_free_bytes,
        swap_used_mb: l.swap_used_mb,
        mem_pressure: pressure,
    }
}

/// Pick the machine for `req.repo`, and say why. A requested machine is used as is when it
/// qualifies (online, has the repo, can dispatch), with a warning when it is over capacity or
/// short of memory. A location (`@remote` / `@local`) keeps only the online machines there,
/// then follows the rules below with the rule `location`. A preferred location does the same
/// while a machine there can take it, and is no limit when none can. Otherwise, among the online machines
/// that can dispatch and have the repo or can clone it (a machine new to the fleet takes work
/// before anyone sets its repos up):
///
/// 1. a machine short of disk only when every one is;
/// 2. a session that builds ([`Work::Build`], or a project over weight 1 when nobody said) only
///    goes to a light machine when there is no heavy one, however busy those are;
/// 3. a machine under memory pressure only when every one is;
/// 4. a light session ([`Work::Light`]) goes to a light machine while one has room (busy weight
///    within capacity, no pressure), then to a heavy one with room;
/// 5. a light project (weight 1 or less) takes 0.5 off a light machine with room;
/// 6. a machine that has to clone the repo takes +0.1;
/// 7. the lowest score wins; ties rotate. A winner over capacity still takes the session, with
///    a warning.
pub fn choose(
    candidates: &[Candidate<'_>],
    req: &Request<'_>,
) -> Result<Placement, PlacementError> {
    if let Target::Prefer(location) = req.requested {
        let at = |requested| choose(candidates, &Request { requested, ..*req });
        return match at(Target::Location(location)) {
            Err(PlacementError::NoLocation { .. } | PlacementError::NoLocationRepo { .. }) => {
                choose_by_rules(candidates, req, Some(placement_rule::LOCATION_FALLBACK))
            }
            placed => placed,
        };
    }
    choose_by_rules(candidates, req, None)
}

/// [`choose`] by the rules; `rule` is said to be why when given.
fn choose_by_rules(
    candidates: &[Candidate<'_>],
    req: &Request<'_>,
    rule: Option<&str>,
) -> Result<Placement, PlacementError> {
    let repo = req.repo;
    let clonable = clone_source(candidates, repo).is_some();
    let takes = |r: &MachineReport| has_repo(r, repo) || (clonable && can_clone(r));
    let project_weight = repo_weight(req.weights, candidates, repo);
    let weight_of =
        |c: &Candidate<'_>| weight_on(c.report, project_weight, req.work == Work::Light);
    let busy_of = |c: &Candidate<'_>| {
        active_weight(req.weights, c.report, req.is_light) + c.pending + weight_of(c)
    };
    let mut able: Vec<&Candidate<'_>> = match req.requested {
        Target::Machine(name) => {
            let c = candidates
                .iter()
                .find(|c| c.name == name)
                .ok_or_else(|| PlacementError::UnknownMachine(name.into()))?;
            if !c.online {
                return Err(PlacementError::Offline(name.into()));
            }
            if !takes(c.report) {
                return Err(PlacementError::NoRepo {
                    machine: Some(name.into()),
                    repo: repo.into(),
                });
            }
            if !can_dispatch(c.report) {
                return Err(PlacementError::NoCapability(name.into()));
            }
            return Ok(explain(
                c,
                repo,
                placement_rule::REQUESTED,
                weight_of(c),
                busy_of(c),
                false,
            ));
        }
        Target::Location(location) => {
            let here: Vec<&Candidate<'_>> = candidates
                .iter()
                .filter(|c| {
                    c.online && effective_location(c.report) == location && can_dispatch(c.report)
                })
                .collect();
            if here.is_empty() {
                return Err(PlacementError::NoLocation { location });
            }
            let able: Vec<&Candidate<'_>> = here.into_iter().filter(|c| takes(c.report)).collect();
            if able.is_empty() {
                return Err(PlacementError::NoLocationRepo {
                    location,
                    repo: repo.into(),
                });
            }
            able
        }
        Target::Auto | Target::Prefer(_) => {
            let takers: Vec<&Candidate<'_>> = candidates
                .iter()
                .filter(|c| c.online && takes(c.report))
                .collect();
            if takers.is_empty() {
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
            let able: Vec<&Candidate<'_>> = takers
                .into_iter()
                .filter(|c| can_dispatch(c.report))
                .collect();
            if able.is_empty() {
                return Err(PlacementError::NoCandidate { repo: repo.into() });
            }
            able
        }
    };
    let only = able.len() == 1;
    // A machine short of disk only takes the session when every machine is.
    if able.iter().any(|c| !low_disk(c.report)) {
        able.retain(|c| !low_disk(c.report));
    }
    let light = |c: &Candidate<'_>| role(c.report) == MachineRole::Light;
    let builds = match req.work {
        Work::Build => true,
        Work::Light => false,
        Work::ByProject => project_weight > LIGHT,
    };
    // A session that builds only goes to a light machine when nothing else is left. Before the
    // memory rule: builds need more than such a machine has, also when the others are short.
    let kept_off = builds && able.iter().any(|c| light(c)) && able.iter().any(|c| !light(c));
    if kept_off {
        able.retain(|c| !light(c));
    }
    // A machine short of memory, likewise.
    let all_pressed = able.iter().all(|c| under_pressure(c.report));
    if !all_pressed {
        able.retain(|c| !under_pressure(c.report));
    }
    let mut scored: Vec<Scored<'_>> = able
        .iter()
        .map(|c| {
            let busy = busy_of(c);
            let cloning = !has_repo(c.report, repo);
            let s = score(c.report, busy) + if cloning { CLONE_TERM } else { 0.0 };
            Scored {
                c,
                busy,
                room: busy <= capacity(c.report) + 1e-9 && !under_pressure(c.report),
                // A non-finite score (bad probe output) ranks worst but stays a candidate.
                score: if s.is_finite() { s } else { f64::MAX },
            }
        })
        .collect();
    let with_room = |s: &Scored<'_>| light(s.c) && s.room;
    if req.work == Work::Light {
        if scored.iter().any(with_room) {
            scored.retain(with_room);
        } else if scored.iter().any(|s| s.room) {
            // Full: elsewhere, also when its score is still the lowest.
            scored.retain(|s| s.room);
        }
    } else if !builds {
        for s in scored.iter_mut().filter(|s| with_room(s)) {
            s.score -= LIGHT_MACHINE_BONUS;
        }
    }
    let best = scored.iter().map(|s| s.score).fold(f64::INFINITY, f64::min);
    let all_busy = scored.iter().all(|s| !s.room);
    let mut tied: Vec<&Scored<'_>> = scored.iter().filter(|s| s.score - best < 1e-9).collect();
    tied.sort_by(|a, b| a.c.name.cmp(b.c.name));
    let won = tied[req.round_robin % tied.len()];
    let rule = if let Some(rule) = rule {
        rule
    } else if req.work == Work::Light && with_room(won) && !only {
        placement_rule::LIGHT_PREFERRED
    } else if matches!(req.requested, Target::Location(_)) {
        placement_rule::LOCATION
    } else if kept_off {
        placement_rule::KEPT_OFF_LIGHT
    } else if all_pressed && !only {
        placement_rule::ALL_UNDER_PRESSURE
    } else if all_busy && !only {
        placement_rule::ALL_BUSY
    } else if only {
        placement_rule::ONLY_CHOICE
    } else if !builds && with_room(won) {
        placement_rule::LIGHT_PREFERRED
    } else {
        placement_rule::LEAST_LOADED
    };
    Ok(explain(
        won.c,
        repo,
        rule,
        weight_of(won.c),
        won.busy,
        // Not all of them: a light one may have room.
        (all_busy || all_pressed) && !kept_off,
    ))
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
        place(machines, repo, requested, rr, &Weights::new()).map(|p| p.machine)
    }

    fn place(
        machines: &[(&str, &MachineReport, bool)],
        repo: &str,
        requested: Option<&str>,
        rr: usize,
        weights: &Weights,
    ) -> Result<Placement, PlacementError> {
        let c: Vec<Candidate<'_>> = machines
            .iter()
            .map(|(name, report, online)| Candidate {
                name,
                report,
                online: *online,
                pending: 0.0,
            })
            .collect();
        choose(
            &c,
            &Request {
                repo,
                requested: parse_target(requested),
                weights,
                work: Work::ByProject,
                is_light: &|_| false,
                round_robin: rr,
            },
        )
    }

    /// The score of the machine as it is, with no new session (medium sessions).
    fn score1(r: &MachineReport) -> f64 {
        score(r, active_weight(&Weights::new(), r, &|_| false))
    }

    #[test]
    fn score_adds_each_pressure_term() {
        let mut r = report(&[], &[]);
        assert_eq!(score1(&r), 0.0);
        r.sessions = working(2);
        r.load.load1 = Some(2.0);
        r.load.mem_free = Some(0.75);
        r.load.swap_used_mb = Some(10.0);
        r.load.custom = Some(0.25);
        // Two medium sessions (4 of 8), load 2/4, a quarter of memory used, swap, the probe.
        let expected = 0.5 + 0.5 + 0.5 + 0.25 + 0.25;
        assert!((score1(&r) - expected).abs() < 1e-9);
    }

    #[test]
    fn busy_weight_is_against_the_machines_own_capacity() {
        let mut r = report(&[], &[]);
        r.sessions = working(2);
        assert_eq!(score1(&r), 0.5);
        r.max_sessions = Some(2);
        assert_eq!(
            score1(&r),
            2.0,
            "an older agent's max_sessions is its capacity"
        );
        r.max_sessions = Some(0);
        assert_eq!(score1(&r), 4.0);
        r.capacity = Some(16);
        assert_eq!(score1(&r), 0.25, "capacity wins over max_sessions");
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
        assert_eq!(score1(&r), 0.5, "two of four medium sessions count");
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
        assert_eq!(score1(&r), 2.0);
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
        assert_eq!(score1(&with_disk(r.clone(), 50, 100)), 0.0);
        assert_eq!(score1(&with_disk(r.clone(), 20, 100)), 0.0);
        assert!((score1(&with_disk(r.clone(), 10, 100)) - 0.5).abs() < 1e-9);
        assert!((score1(&with_disk(r, 0, 100)) - 1.0).abs() < 1e-9);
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

    #[test]
    fn a_requested_machine_that_clones_takes_a_repo_it_lacks() {
        let has = report(&["app"], &["dispatch"]);
        let cloner = report(&["lib"], &["dispatch", "clone"]);
        let m = [("has", &has, true), ("cloner", &cloner, true)];
        let cands: Vec<Candidate<'_>> = m
            .iter()
            .map(|(name, report, online)| Candidate {
                name,
                report,
                online: *online,
                pending: 0.0,
            })
            .collect();
        // By name or project: the project `has`'s copy comes from.
        for repo in ["app", "acme/app"] {
            assert_eq!(pick(&m, repo, Some("cloner"), 0).unwrap(), "cloner");
            assert_eq!(clone_source(&cands, repo).as_deref(), Some("acme/app"));
        }
        // An owner/repo no machine has is cloned as written; a bare name is not.
        assert_eq!(pick(&m, "acme/new", Some("cloner"), 0).unwrap(), "cloner");
        assert_eq!(
            clone_source(&cands, "acme/new").as_deref(),
            Some("acme/new")
        );
        assert!(matches!(
            pick(&m, "nothing", Some("cloner"), 0),
            Err(PlacementError::NoRepo { .. })
        ));
        // Placed automatically, a session still goes where the repo is.
        assert_eq!(pick(&m, "app", None, 0).unwrap(), "has");
    }

    // The owner's fleet: a light laptop (16 cores, 128 GB: capacity 5) and two heavy minis
    // (18 cores, 64 GB: capacity 12), each with every repo.

    const GIB: u64 = 1 << 30;

    fn machine(role: MachineRole, cap: u32, cores: u32, mem_gib: u64) -> MachineReport {
        let mut r = report(&["mobile-app", "route-planner", "pooltime"], &["dispatch"]);
        r.role = Some(role);
        r.capacity = Some(cap);
        r.load.cores = cores;
        r.load.load1 = Some(0.0);
        r.load.mem_free = Some(0.8);
        r.load.mem_pressure = Some(false);
        r.resources.mem_total_bytes = Some(mem_gib * GIB);
        r
    }

    fn laptop() -> MachineReport {
        machine(MachineRole::Light, 5, 16, 128)
    }

    fn mini() -> MachineReport {
        machine(MachineRole::Heavy, 12, 18, 64)
    }

    fn owner_weights() -> Weights {
        Weights::from([
            ("mobile-app".to_owned(), HEAVY),
            ("route-planner".to_owned(), MEDIUM),
            // By GitHub project, as `[fleet.weights]` may name it.
            ("acme/pooltime".to_owned(), LIGHT),
        ])
    }

    /// `n` working sessions of `repo` on `r` (cwd inside its checkout).
    fn run(r: &mut MachineReport, repo: &str, n: usize) {
        for i in 0..n {
            r.sessions.push(SessionInfo {
                session_id: format!("{repo}-{}-{i}", r.sessions.len()),
                state: SessionState::Working,
                cwd: format!("/r/{repo}/.claude/worktrees/w{i}"),
                ..Default::default()
            });
        }
    }

    fn fleet_pick(
        laptop: &MachineReport,
        a: &MachineReport,
        b: &MachineReport,
        repo: &str,
    ) -> Placement {
        place(
            &[
                ("laptop", laptop, true),
                ("mini-a", a, true),
                ("mini-b", b, true),
            ],
            repo,
            None,
            0,
            &owner_weights(),
        )
        .unwrap()
    }

    #[test]
    fn session_weights_come_from_the_project_or_the_repo_holding_the_cwd() {
        let w = owner_weights();
        let r = mini();
        let s = |project: &str, cwd: &str| SessionInfo {
            project: project.into(),
            cwd: cwd.into(),
            ..Default::default()
        };
        assert_eq!(
            session_weight(&w, &r, &s("acme/mobile-app", ""), false),
            HEAVY
        );
        assert_eq!(
            session_weight(&w, &r, &s("acme/pooltime/web", ""), false),
            LIGHT,
            "a subfolder project counts as its repo"
        );
        assert_eq!(
            session_weight(&w, &r, &s("", "/r/mobile-app/.claude/worktrees/x"), false),
            HEAVY,
            "by the repo whose folder holds the cwd"
        );
        assert_eq!(
            session_weight(&w, &r, &s("", "/r/pooltime"), false),
            LIGHT,
            "the repo's GitHub project"
        );
        assert_eq!(session_weight(&w, &r, &s("", "/elsewhere"), false), MEDIUM);
        assert_eq!(
            session_weight(&w, &r, &s("", "/r/mobile-application"), false),
            MEDIUM
        );
    }

    #[test]
    fn heavy_work_goes_to_a_mini_however_busy() {
        let idle_laptop = laptop();
        let mut a = mini();
        run(&mut a, "mobile-app", 2);
        a.load.load1 = Some(6.0);
        let mut b = mini();
        run(&mut b, "route-planner", 1);
        let p = fleet_pick(&idle_laptop, &a, &b, "mobile-app");
        assert_eq!(p.machine, "mini-b");
        assert_eq!(p.rule, placement_rule::KEPT_OFF_LIGHT);
        assert_eq!((p.weight, p.busy, p.capacity), (HEAVY, 5.0, 12.0));
        assert!(p.warning.is_none());
        assert!(
            p.summary.starts_with("mini-b: kept off the light machines"),
            "{}",
            p.summary
        );
        assert!(p.summary.contains("busy 5/12"), "{}", p.summary);
        assert!(p.summary.contains("load 0.0/18"), "{}", p.summary);
        assert!(p.summary.contains("51.2 GB free"), "{}", p.summary);

        // Both minis full: still one of them.
        let mut a = mini();
        run(&mut a, "mobile-app", 4);
        let mut b = mini();
        run(&mut b, "mobile-app", 4);
        let p = fleet_pick(&idle_laptop, &a, &b, "mobile-app");
        assert_eq!(p.machine, "mini-a");
        assert_eq!(p.rule, placement_rule::KEPT_OFF_LIGHT);
        let w = p.warning.unwrap();
        assert!(w.ends_with("started anyway"), "not every machine is: {w}");
    }

    #[test]
    fn light_work_prefers_the_laptop_while_it_has_room_else_a_mini() {
        let mut l = laptop();
        l.load.load1 = Some(4.0);
        let a = mini();
        let b = mini();
        let p = fleet_pick(&l, &a, &b, "pooltime");
        assert_eq!(p.machine, "laptop");
        assert_eq!(p.rule, placement_rule::LIGHT_PREFERRED);
        assert_eq!(p.weight, LIGHT);

        // The laptop full (busy 5 + 1 > 5): a mini.
        run(&mut l, "pooltime", 5);
        let p = fleet_pick(&l, &a, &b, "pooltime");
        assert!(p.machine.starts_with("mini"), "{p:?}");
        assert_eq!(p.rule, placement_rule::LEAST_LOADED);

        // Under memory pressure: a mini too.
        let mut l = laptop();
        l.load.mem_pressure = Some(true);
        let p = fleet_pick(&l, &a, &b, "pooltime");
        assert!(p.machine.starts_with("mini"), "{p:?}");
    }

    #[test]
    fn medium_work_goes_to_the_least_loaded_mini() {
        let mut l = laptop();
        l.load.load1 = Some(8.0);
        let mut a = mini();
        run(&mut a, "route-planner", 2);
        let mut b = mini();
        run(&mut b, "route-planner", 1);
        b.load.load1 = Some(2.0);
        let p = fleet_pick(&l, &a, &b, "route-planner");
        // laptop: 4/5 + 8/16; mini-a: 6/12; mini-b: 4/12 + 2/18 (all + 0.4 memory).
        assert_eq!(p.machine, "mini-b");
        assert_eq!(p.rule, placement_rule::KEPT_OFF_LIGHT);
        assert_eq!(p.weight, MEDIUM);
        let idle = laptop();
        let p = fleet_pick(&idle, &mini(), &mini(), "route-planner");
        assert_eq!(p.machine, "mini-a");
        let mut a = mini();
        a.load.load1 = Some(18.0);
        let mut b = mini();
        b.load.load1 = Some(18.0);
        let p = fleet_pick(&idle, &a, &b, "route-planner");
        assert_eq!(p.machine, "mini-a", "nor from loaded minis");
    }

    /// Places `work` in `repo` on the named machines that are online.
    fn place_work(
        machines: &[(&str, &MachineReport, bool)],
        repo: &str,
        requested: Target<'_>,
        work: Work,
    ) -> Placement {
        let c: Vec<Candidate<'_>> = machines
            .iter()
            .map(|(name, report, online)| Candidate {
                name,
                report,
                online: *online,
                pending: 0.0,
            })
            .collect();
        choose(
            &c,
            &Request {
                repo,
                requested,
                weights: &owner_weights(),
                work,
                is_light: &|s| s.name == "light",
                round_robin: 0,
            },
        )
        .unwrap()
    }

    #[test]
    fn a_light_session_goes_to_the_light_machine_while_it_is_up_and_has_room() {
        // Its own load and an idle mini next to it don't matter, nor how heavy its project is.
        let mut light = machine(MachineRole::Light, 4, 10, 16);
        light.load.load1 = Some(9.0);
        light.load.mem_free = Some(0.2);
        let a = mini();
        let remote = Target::Location(MachineLocation::Remote);
        for requested in [
            Target::Auto,
            remote,
            Target::Prefer(MachineLocation::Remote),
        ] {
            for repo in ["mobile-app", "route-planner", "pooltime"] {
                let on = |light: &MachineReport, up| {
                    let m = [("light-1", light, up), ("mini-a", &a, true)];
                    place_work(&m, repo, requested, Work::Light)
                };
                let p = on(&light, true);
                assert_eq!(p.machine, "light-1", "{repo}");
                assert_eq!(p.rule, placement_rule::LIGHT_PREFERRED);
                assert_eq!((p.weight, p.busy), (LIGHT, 1.0), "little there");

                assert_eq!(on(&light, false).machine, "mini-a", "down");

                // Full: the sessions there count little too, but for those that aren't light.
                let mut full = light.clone();
                run(&mut full, "mobile-app", 3);
                full.sessions
                    .iter_mut()
                    .for_each(|s| s.name = "light".into());
                assert_eq!(on(&full, true).busy, 4.0);
                assert_eq!(on(&full, true).machine, "light-1", "one more fits");
                run(&mut full, "pooltime", 1);
                assert_eq!(on(&full, true).machine, "mini-a", "full");
                // Also one that is otherwise quiet, next to a loaded mini with room.
                full.load.load1 = Some(0.0);
                full.load.mem_free = Some(0.9);
                let mut loaded = mini();
                loaded.load.load1 = Some(40.0);
                let m = [("light-1", &full, true), ("mini-a", &loaded, true)];
                let p = place_work(&m, repo, requested, Work::Light);
                assert_eq!(p.machine, "mini-a", "full, but quiet");

                let mut short = light.clone();
                short.load.mem_pressure = Some(true);
                assert_eq!(on(&short, true).machine, "mini-a", "short of memory");
            }
        }
        // It may build elsewhere, so there it counts as its project does.
        let p = place_work(&[("mini-a", &a, true)], "mobile-app", remote, Work::Light);
        assert_eq!(p.weight, HEAVY);
    }

    #[test]
    fn a_session_that_builds_goes_to_a_building_machine() {
        let light = machine(MachineRole::Light, 16, 10, 16);
        // Full, short of memory and loaded: still the one that can build.
        let mut a = mini();
        run(&mut a, "mobile-app", 9);
        a.load.load1 = Some(60.0);
        a.load.mem_pressure = Some(true);
        for (repo, work) in [
            ("pooltime", Work::Build),
            ("mobile-app", Work::Build),
            ("mobile-app", Work::ByProject),
            ("route-planner", Work::ByProject),
        ] {
            for requested in [Target::Auto, Target::Location(MachineLocation::Remote)] {
                let m = [("light-1", &light, true), ("mini-a", &a, true)];
                let p = place_work(&m, repo, requested, work);
                assert_eq!(p.machine, "mini-a", "{repo} {work:?}");
            }
            // With no such machine left it starts all the same.
            let m = [("light-1", &light, true), ("mini-a", &a, false)];
            let p = place_work(&m, repo, Target::Auto, work);
            assert_eq!(p.machine, "light-1", "{repo} {work:?}");
        }
    }

    #[test]
    fn a_machine_under_pressure_is_skipped_unless_all_are() {
        let l = laptop();
        let mut a = mini();
        a.load.mem_pressure = Some(true);
        let mut b = mini();
        run(&mut b, "route-planner", 3);
        b.load.load1 = Some(9.0);
        let p = fleet_pick(&l, &a, &b, "mobile-app");
        assert_eq!(p.machine, "mini-b", "the idle mini is short of memory");
        assert!(p.warning.is_none());

        let mut l = laptop();
        l.load.mem_pressure = Some(true);
        let mut b = mini();
        b.load.mem_pressure = Some(true);
        b.load.load1 = Some(9.0);
        let p = fleet_pick(&l, &a, &b, "route-planner");
        assert_eq!(p.machine, "mini-a");
        assert_eq!(p.rule, placement_rule::KEPT_OFF_LIGHT);
        let p = fleet_pick(&l, &a, &b, "pooltime");
        assert_eq!(p.rule, placement_rule::ALL_UNDER_PRESSURE);
        assert!(p.mem_pressure);
        let w = p.warning.unwrap();
        assert!(
            w.contains("short of memory") && w.contains("least bad"),
            "{w}"
        );
        assert!(p.summary.contains("memory pressure"), "{}", p.summary);
    }

    #[test]
    fn all_busy_means_the_least_bad_machine_with_a_warning() {
        let mut l = mini();
        run(&mut l, "mobile-app", 4);
        l.load.load1 = Some(30.0);
        let mut a = mini();
        run(&mut a, "mobile-app", 4);
        a.load.load1 = Some(20.0);
        let mut b = mini();
        run(&mut b, "mobile-app", 4);
        b.load.load1 = Some(12.0);
        let p = fleet_pick(&l, &a, &b, "route-planner");
        assert_eq!(p.machine, "mini-b");
        assert_eq!(p.rule, placement_rule::ALL_BUSY);
        assert_eq!(p.busy, 14.0);
        let w = p.warning.expect("over capacity");
        assert!(w.contains("over capacity (busy 14/12)"), "{w}");
        assert!(p.summary.contains("all busy: least bad"), "{}", p.summary);
    }

    #[test]
    fn a_requested_machine_is_honoured_with_a_warning() {
        let l = laptop();
        let a = mini();
        let b = mini();
        let p = place(
            &[
                ("laptop", &l, true),
                ("mini-a", &a, true),
                ("mini-b", &b, true),
            ],
            "mobile-app",
            Some("laptop"),
            0,
            &owner_weights(),
        )
        .unwrap();
        assert_eq!(p.machine, "laptop", "heavy work, but asked for");
        assert_eq!(p.rule, placement_rule::REQUESTED);
        assert!(p.warning.is_none(), "it has room");

        let mut full = laptop();
        run(&mut full, "mobile-app", 2);
        full.load.mem_pressure = Some(true);
        let p = place(
            &[("laptop", &full, true), ("mini-a", &a, true)],
            "mobile-app",
            Some("laptop"),
            0,
            &owner_weights(),
        )
        .unwrap();
        assert_eq!(p.machine, "laptop");
        let w = p.warning.unwrap();
        assert!(
            w.contains("over capacity (busy 9/5) and short of memory") && w.contains("as asked"),
            "{w}"
        );
    }

    #[test]
    fn a_burst_spreads_out_because_provisional_placements_count() {
        let (l, a, b) = (laptop(), mini(), mini());
        let machines = [("laptop", &l), ("mini-a", &a), ("mini-b", &b)];
        let mut pending = [0.0f64; 3];
        let mut placed = Vec::new();
        for rr in 0..4 {
            let c: Vec<Candidate<'_>> = machines
                .iter()
                .zip(pending)
                .map(|((name, report), pending)| Candidate {
                    name,
                    report,
                    online: true,
                    pending,
                })
                .collect();
            let p = choose(
                &c,
                &Request {
                    repo: "mobile-app",
                    requested: Target::Auto,
                    weights: &owner_weights(),
                    work: Work::ByProject,
                    is_light: &|_| false,
                    round_robin: rr * 7,
                },
            )
            .unwrap();
            let i = machines.iter().position(|m| m.0 == p.machine).unwrap();
            pending[i] += p.weight;
            placed.push(p.machine);
        }
        assert_eq!(
            placed,
            ["mini-a", "mini-b", "mini-a", "mini-b"],
            "alternates"
        );
    }

    #[test]
    fn sticky_used_swap_alone_does_not_skip_a_machine() {
        let l = laptop();
        let mut a = mini();
        a.load.swap_used_mb = Some(4096.0);
        let mut b = mini();
        run(&mut b, "route-planner", 2);
        let p = fleet_pick(&l, &a, &b, "mobile-app");
        // mini-a: 3/12 + 0.4 + 0.25 swap; mini-b: 7/12 + 0.4.
        assert_eq!(p.machine, "mini-a", "swap is a small term, not a skip");
        assert!(p.summary.contains("swap 4.0 GB"), "{}", p.summary);
        assert!(p.warning.is_none());
    }

    #[test]
    fn an_old_agent_is_a_heavy_machine_with_max_sessions_as_capacity() {
        let mut old = report(&["mobile-app"], &["dispatch"]);
        old.max_sessions = Some(8);
        assert_eq!(role(&old), MachineRole::Heavy);
        assert_eq!(capacity(&old), 8.0);
        let l = laptop();
        let p = place(
            &[("laptop", &l, true), ("old", &old, true)],
            "mobile-app",
            None,
            0,
            &owner_weights(),
        )
        .unwrap();
        assert_eq!(p.machine, "old");
        // An unknown role from a newer agent reads as heavy.
        let r: MachineReport = serde_json::from_value(serde_json::json!({"role": "gpu"})).unwrap();
        assert_eq!(r.role, Some(MachineRole::Heavy));
    }
    fn at(r: &MachineReport, loc: MachineLocation) -> MachineReport {
        let mut r = r.clone();
        r.location = Some(loc);
        r
    }

    #[test]
    fn parse_target_reads_locations_and_machine_names() {
        assert_eq!(parse_target(None), Target::Auto);
        assert_eq!(
            parse_target(Some("@remote")),
            Target::Location(MachineLocation::Remote)
        );
        assert_eq!(
            parse_target(Some("@LOCAL")),
            Target::Location(MachineLocation::Local)
        );
        assert_eq!(parse_target(Some("remote")), Target::Machine("remote"));
        assert_eq!(parse_target(Some("@mini-1")), Target::Machine("@mini-1"));
        assert_eq!(parse_target(Some("mini-1")), Target::Machine("mini-1"));
    }

    #[test]
    fn location_target_only_considers_tagged_machines() {
        let laptop = at(&report(&["app"], &["dispatch"]), MachineLocation::Local);
        let mut mini = at(&report(&["app"], &["dispatch"]), MachineLocation::Remote);
        run(&mut mini, "app", 2);
        let m = [("laptop", &laptop, true), ("mini-1", &mini, true)];
        // Unasked, the idle laptop wins.
        assert_eq!(pick(&m, "app", None, 0).unwrap(), "laptop");
        let p = place(&m, "app", Some("@remote"), 0, &Weights::new()).unwrap();
        assert_eq!(p.machine, "mini-1");
        assert_eq!(p.rule, placement_rule::LOCATION);
        assert!(p.summary.starts_with("mini-1:"), "{}", p.summary);
        assert_eq!(pick(&m, "app", Some("@local"), 0).unwrap(), "laptop");
        // An untagged machine is remote.
        let plain = report(&["app"], &["dispatch"]);
        let m = [("laptop", &laptop, true), ("mini-1", &plain, true)];
        assert_eq!(pick(&m, "app", Some("@remote"), 0).unwrap(), "mini-1");
    }

    #[test]
    fn the_default_prefers_a_location_only_in_a_fleet_with_both() {
        use MachineLocation::{Local, Remote};
        assert_eq!(
            default_target(StartOn::Remote, [Local, Remote]),
            Target::Prefer(Remote)
        );
        assert_eq!(
            default_target(StartOn::Local, [Remote, Local]),
            Target::Prefer(Local)
        );
        for (on, known) in [
            (StartOn::Any, vec![Local, Remote]),
            (StartOn::Remote, vec![Local, Local]),
            (StartOn::Remote, vec![Remote]),
            (StartOn::Local, vec![Remote]),
            (StartOn::Remote, vec![]),
        ] {
            assert_eq!(default_target(on, known.clone()), Target::Auto, "{known:?}");
        }
    }

    #[test]
    fn a_preferred_location_is_used_while_a_machine_there_can_take_it() {
        let laptop = at(&report(&["app"], &["dispatch"]), MachineLocation::Local);
        let mut mini = at(&report(&["app"], &["dispatch"]), MachineLocation::Remote);
        run(&mut mini, "app", 9);
        let elsewhere = report(&["other"], &["dispatch"]);
        let too_old = report(&["app"], &[]);
        let prefer = |mini: &MachineReport, online| {
            let c = [("laptop", &laptop, true), ("mini-1", mini, online)].map(
                |(name, report, online)| Candidate {
                    name,
                    report,
                    online,
                    pending: 0.0,
                },
            );
            choose(
                &c,
                &Request {
                    repo: "app",
                    requested: Target::Prefer(MachineLocation::Remote),
                    weights: &Weights::new(),
                    work: Work::ByProject,
                    is_light: &|_| false,
                    round_robin: 0,
                },
            )
            .unwrap()
        };
        // Also over capacity, next to an idle laptop.
        let p = prefer(&mini, true);
        assert_eq!(
            (p.machine.as_str(), p.rule.as_str()),
            ("mini-1", "location")
        );
        // Offline, without the repo (and no way to clone it), or unable to start one.
        for (m, online) in [(&mini, false), (&elsewhere, true), (&too_old, true)] {
            let p = prefer(m, online);
            assert_eq!(
                (p.machine.as_str(), p.rule.as_str()),
                ("laptop", "location_fallback")
            );
            assert!(
                p.summary
                    .starts_with("laptop: no remote machine can take it · "),
                "{}",
                p.summary
            );
        }
    }

    #[test]
    fn location_target_without_candidates_errors() {
        let laptop = at(&report(&["app"], &["dispatch"]), MachineLocation::Local);
        let other = at(&report(&["app"], &["dispatch"]), MachineLocation::Local);
        let m = [("laptop", &laptop, true), ("other", &other, true)];
        let e = pick(&m, "app", Some("@remote"), 0).unwrap_err();
        assert_eq!(
            e,
            PlacementError::NoLocation {
                location: MachineLocation::Remote
            }
        );
        assert_eq!(
            e.to_string(),
            "no online remote machine can take this session"
        );
        // An offline one does not count.
        let mini = report(&["app"], &["dispatch"]);
        let m = [("laptop", &laptop, true), ("mini-1", &mini, false)];
        assert!(matches!(
            pick(&m, "app", Some("@remote"), 0),
            Err(PlacementError::NoLocation { .. })
        ));
    }

    #[test]
    fn location_target_uses_clone_fallback_like_requested() {
        let laptop = at(&report(&["app"], &["dispatch"]), MachineLocation::Local);
        let mut mini = report(&[], &["dispatch", capability::CLONE]);
        mini.location = Some(MachineLocation::Remote);
        let m = [("laptop", &laptop, true), ("mini-1", &mini, true)];
        let p = place(&m, "app", Some("@remote"), 0, &Weights::new()).unwrap();
        assert_eq!(p.machine, "mini-1");
        assert_eq!(p.rule, placement_rule::LOCATION);
        // One that cannot clone is refused.
        let bare = report(&[], &["dispatch"]);
        let m = [("laptop", &laptop, true), ("mini-1", &bare, true)];
        let e = pick(&m, "app", Some("@remote"), 0).unwrap_err();
        assert_eq!(
            e,
            PlacementError::NoLocationRepo {
                location: MachineLocation::Remote,
                repo: "app".into()
            }
        );
        assert_eq!(
            e.to_string(),
            "no online remote machine has repo app or can clone it"
        );
        // Load decides, not who has a copy.
        let mut busy_has = report(&["app"], &["dispatch"]);
        run(&mut busy_has, "app", 2);
        let m = [
            ("laptop", &laptop, true),
            ("mini-1", &mini, true),
            ("mini-2", &busy_has, true),
        ];
        assert_eq!(pick(&m, "app", Some("@remote"), 0).unwrap(), "mini-1");
    }

    #[test]
    fn an_automatic_pick_takes_a_less_loaded_machine_that_can_clone() {
        let mut has = report(&["app"], &["dispatch"]);
        let fresh = report(&[], &["dispatch", capability::CLONE]);
        let old = report(&[], &["dispatch"]);
        // As loaded as each other: the one with a copy, whoever's turn it is.
        for rr in 0..3 {
            let m = [("mini-1", &has, true), ("mini-2", &fresh, true)];
            assert_eq!(pick(&m, "app", None, rr).unwrap(), "mini-1");
        }
        // One session more there: the new machine, which clones the repo first.
        run(&mut has, "app", 1);
        let m = [("mini-1", &has, true), ("mini-2", &fresh, true)];
        let p = place(&m, "app", None, 0, &Weights::new()).unwrap();
        assert_eq!(p.machine, "mini-2");
        assert_eq!(p.rule, placement_rule::LEAST_LOADED);
        assert!(p.summary.ends_with("clones the repo first"), "{p:?}");
        // By its GitHub project too, and when the only copy is on a machine that is off.
        assert_eq!(pick(&m, "acme/app", None, 0).unwrap(), "mini-2");
        // Its owner's own spelling of it is the same project.
        assert_eq!(pick(&m, "Acme/App", None, 0).unwrap(), "mini-2");
        assert_eq!(repo_name(&has, "Acme/App"), Some("app"));
        let m = [("mini-1", &has, false), ("mini-2", &fresh, true)];
        assert_eq!(pick(&m, "app", None, 0).unwrap(), "mini-2");
        // Not one whose agent can't clone, nor a repo nobody knows the project of.
        let m = [("mini-1", &has, true), ("mini-2", &old, true)];
        assert_eq!(pick(&m, "app", None, 0).unwrap(), "mini-1");
        let m = [("mini-2", &fresh, true)];
        assert!(pick(&m, "app", None, 0).is_err());
    }
}
