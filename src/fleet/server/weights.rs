//! Project weights for placement: `[fleet.weights]` in `config.toml`, read again whenever the
//! file changes (by hand, `pooltime server weights --set`, or an Apply from a view), and what
//! projects are seen to cost, kept in `fleet.db` to suggest better weights. A suggestion is
//! never applied on its own.

use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use super::placement::{self, Weights};
use crate::config::{MachineCfg, ProjectWeight};
use crate::fleet::proto::{MachineReport, StartOn};

/// Samples older than this are dropped.
pub const KEEP_SAMPLES: Duration = Duration::from_secs(7 * 86_400);
/// At most this many samples per project (the newest).
const MAX_SAMPLES_PER_PROJECT: i64 = 5_000;
/// A machine is sampled at most this often.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(60);
/// A suggestion needs samples from at least this many sessions of the project.
pub const MIN_SESSIONS: u32 = 5;
/// ... and an observed cost at least this far from the current weight.
const MIN_GAP: f64 = 0.75;

/// `config.toml` as far as the weights go.
#[derive(Default, Deserialize)]
struct FileOnly {
    #[serde(default)]
    fleet: FleetOnly,
}

#[derive(Default, Deserialize)]
struct FleetOnly {
    #[serde(default)]
    weights: BTreeMap<String, ProjectWeight>,
    #[serde(default)]
    start_on: StartOn,
    #[serde(default)]
    machines: Machines,
}

/// `[fleet.machines]`, by the machines' names.
pub type Machines = BTreeMap<String, MachineCfg>;

/// `[fleet.weights]` of the config file text.
pub fn parse(text: &str) -> anyhow::Result<Weights> {
    parse_all(text).map(|(w, _, _)| w)
}

/// `[fleet.weights]`, `[fleet] start_on` and `[fleet.machines]` of the config file text.
fn parse_all(text: &str) -> anyhow::Result<(Weights, StartOn, Machines)> {
    let f: FileOnly = toml::from_str(text).map_err(|e| crate::config::unquoted(text, &e))?;
    Ok((
        crate::config::weight_map(&f.fleet.weights),
        f.fleet.start_on,
        f.fleet.machines,
    ))
}

/// The weights, `start_on` and `[fleet.machines]` from `config.toml`, re-read when its modification time changes. A file that
/// can't be read or parsed keeps what it last had.
pub struct WeightsFile {
    path: Option<PathBuf>,
    seen: Option<SystemTime>,
    weights: Weights,
    start_on: StartOn,
    machines: Option<Machines>,
}

impl WeightsFile {
    /// `weights` (from the config the server started with) until `path` changes.
    pub fn new(path: Option<PathBuf>, weights: Weights) -> WeightsFile {
        let seen = path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok()?.modified().ok());
        WeightsFile {
            path,
            seen,
            weights,
            start_on: StartOn::default(),
            machines: None,
        }
    }

    /// With `machines` as `[fleet.machines]` until the file changes (`None`: it can't be read).
    pub fn with_machines(mut self, machines: Option<Machines>) -> WeightsFile {
        self.machines = machines;
        self
    }

    /// `[fleet.machines]` as [`WeightsFile::current`] last saw it; `None` when it never could be
    /// read.
    pub fn machines(&self) -> Option<&Machines> {
        self.machines.as_ref()
    }

    /// With `on` as `start_on` until the file changes.
    pub fn starting_on(mut self, on: StartOn) -> WeightsFile {
        self.start_on = on;
        self
    }

    /// `start_on` as [`WeightsFile::current`] last saw it.
    pub fn start_on(&self) -> StartOn {
        self.start_on
    }

    /// Read the file at the next [`WeightsFile::current`], changed or not.
    pub fn forget(&mut self) {
        self.seen = None;
    }

    /// The current weights, and whether anything read here changed since the last call.
    pub fn current(&mut self) -> (&Weights, bool) {
        let Some(path) = &self.path else {
            return (&self.weights, false);
        };
        let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if mtime == self.seen {
            return (&self.weights, false);
        }
        self.seen = mtime;
        let read = match std::fs::read_to_string(path) {
            Ok(text) => parse_all(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e.into()),
        };
        match read {
            Ok((w, on, m))
                if w != self.weights
                    || on != self.start_on
                    || Some(&m) != self.machines.as_ref() =>
            {
                self.weights = w;
                self.start_on = on;
                self.machines = Some(m);
                (&self.weights, true)
            }
            Ok(_) => (&self.weights, false),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "fleet weights: config.toml unreadable; keeping the last weights");
                (&self.weights, false)
            }
        }
    }
}

/// Set (or clear) `project`'s weight in `paths`' `config.toml`. Only `[fleet.weights]` changes:
/// comments, key order, other keys and unknown keys stay as they are.
pub fn write(
    paths: &crate::config::Paths,
    project: &str,
    weight: Option<ProjectWeight>,
) -> anyhow::Result<()> {
    let project = project.trim();
    anyhow::ensure!(!project.is_empty(), "name a project");
    rewrite(paths, |text| edit_weights(text, project, weight))
}

/// Set `[fleet] start_on` in `paths`' `config.toml`, leaving the rest as it is.
pub fn write_start_on(paths: &crate::config::Paths, on: StartOn) -> anyhow::Result<()> {
    rewrite(paths, |text| edit_start_on(text, on))
}

/// `text` with `[fleet] start_on` set to `on`.
fn edit_start_on(text: &str, on: StartOn) -> anyhow::Result<String> {
    use toml_edit::{DocumentMut, Item, Table};
    let mut doc: DocumentMut = text.parse()?;
    doc.as_table_mut()
        .entry("fleet")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .context("fleet is not a table")?
        .insert("start_on", toml_edit::value(on.as_str()));
    Ok(doc.to_string())
}

/// Machine `old` is `new` now: its settings (`[fleet.machines.<name>]`) in `paths`'
/// `config.toml` go with it. Whether there were any.
pub fn rename_machine(paths: &crate::config::Paths, old: &str, new: &str) -> anyhow::Result<bool> {
    let text = match std::fs::read_to_string(&paths.config) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(|| format!("reading {}", paths.config.display())),
    };
    if edit_rename(&text, old, new)?.is_none() {
        return Ok(false);
    }
    rewrite(paths, |text| {
        Ok(edit_rename(text, old, new)?.unwrap_or_else(|| text.to_owned()))
    })?;
    Ok(true)
}

/// `text` with `old`'s table under `[fleet.machines]` called `new`; `None` when it has none.
/// It replaces what a machine that had the name `new` before left there.
fn edit_rename(text: &str, old: &str, new: &str) -> anyhow::Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let Some(machines) = doc
        .get_mut("fleet")
        .and_then(|f| f.get_mut("machines"))
        .and_then(|m| m.as_table_like_mut())
    else {
        return Ok(None);
    };
    let Some(its) = machines.remove(old) else {
        return Ok(None);
    };
    machines.insert(new, its);
    Ok(Some(doc.to_string()))
}

/// Replace `paths`' `config.toml` with `edit` of its text, when the result is a valid config.
pub(super) fn rewrite(
    paths: &crate::config::Paths,
    edit: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    let _one = crate::config::config_write_lock();
    let text = match std::fs::read_to_string(&paths.config) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", paths.config.display())),
    };
    let next = edit(&text).with_context(|| format!("editing {}", paths.config.display()))?;
    // The result must still be a valid config.
    toml::from_str::<crate::config::Config>(&next)
        .map_err(|e| crate::config::unquoted(&next, &e))
        .with_context(|| format!("{} would not parse after the edit", paths.config.display()))?;
    paths.ensure()?;
    crate::fsutil::atomic_write(&paths.config, next.as_bytes(), 0o600)
        .with_context(|| format!("writing {}", paths.config.display()))
}

/// `text` with `project`'s entry in `[fleet.weights]` set to `weight` (or removed).
pub fn edit_weights(
    text: &str,
    project: &str,
    weight: Option<ProjectWeight>,
) -> anyhow::Result<String> {
    use toml_edit::{DocumentMut, Item, Table};
    let mut doc: DocumentMut = text.parse()?;
    let root = doc.as_table_mut();
    if !root.contains_key("fleet") {
        let mut t = Table::new();
        t.set_implicit(true);
        root.insert("fleet", Item::Table(t));
    }
    let fleet = root["fleet"]
        .as_table_like_mut()
        .context("fleet is not a table")?;
    match weight {
        Some(w) => {
            if fleet.get("weights").is_none() {
                fleet.insert("weights", Item::Table(Table::new()));
            }
            let weights = fleet
                .get_mut("weights")
                .and_then(|i| i.as_table_like_mut())
                .context("fleet.weights is not a table")?;
            let v = if [1.0, 2.0, 3.0].contains(&w.0) {
                toml_edit::value(w.label())
            } else {
                toml_edit::value(w.0)
            };
            weights.insert(project, v);
        }
        None => {
            if let Some(weights) = fleet.get_mut("weights").and_then(|i| i.as_table_like_mut()) {
                weights.remove(project);
            }
        }
    }
    Ok(doc.to_string())
}

/// One project's sample from one machine tick: its share of the machine's load in weight units.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub project: String,
    pub session_id: String,
    pub cost: f64,
}

/// The name a session's project is filed under: the weight key it matches when one does (so an
/// Apply edits that key), else the repo holding its folder, else its GitHub project.
pub fn project_key(
    weights: &Weights,
    r: &MachineReport,
    s: &crate::fleet::proto::SessionInfo,
) -> Option<String> {
    let keys = placement::session_keys(r, s);
    if let Some(k) = keys.iter().find(|k| weights.contains_key(**k)) {
        return Some((*k).to_owned());
    }
    // The repo's name (the last keys come from the repo holding the folder), else the project.
    let repo = r.repos.iter().find(|x| keys.iter().any(|k| *k == x.name));
    repo.map(|x| x.name.clone())
        .or_else(|| keys.get(1).or(keys.first()).map(|k| (*k).to_owned()))
        .filter(|k| !k.is_empty())
}

/// What `r`'s working sessions cost now: the machine's utilization (the larger of CPU load per
/// core and memory used) times its capacity, split among them by their current weights. The light
/// ones on a light machine (`is_light`) take their share, but say nothing of their projects.
pub fn samples(
    weights: &Weights,
    r: &MachineReport,
    is_light: &dyn Fn(&crate::fleet::proto::SessionInfo) -> bool,
) -> Vec<Sample> {
    let active: Vec<_> = r
        .sessions
        .iter()
        .filter(|s| placement::is_active(s))
        .collect();
    if active.is_empty() {
        return Vec::new();
    }
    let l = &r.load;
    let (Some(load1), cores) = (l.load1, l.cores) else {
        return Vec::new();
    };
    if cores == 0 {
        return Vec::new();
    }
    let used = (1.0 - l.mem_free.unwrap_or(1.0)).clamp(0.0, 1.0);
    let util = (load1 / f64::from(cores)).max(used);
    if !util.is_finite() {
        return Vec::new();
    }
    let total_units = util * placement::capacity(r);
    let ws: Vec<f64> = active
        .iter()
        .map(|s| placement::session_weight(weights, r, s, is_light(s)))
        .collect();
    let sum: f64 = ws.iter().sum();
    active
        .iter()
        .zip(ws)
        .filter(|(s, _)| {
            placement::role(r) != crate::fleet::proto::MachineRole::Light || !is_light(s)
        })
        .filter_map(|(s, w)| {
            Some(Sample {
                project: project_key(weights, r, s)?,
                session_id: s.session_id.clone(),
                cost: total_units * w / sum,
            })
        })
        .collect()
}

/// A project's weight next to what it is seen to cost.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WeightRow {
    pub project: String,
    /// The weight placement uses (medium when not configured).
    pub weight: f64,
    /// `heavy`, `medium`, `light`, or the number.
    pub class: String,
    /// Set in `[fleet.weights]`.
    pub configured: bool,
    /// The median cost seen over the last week, in weight units.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<f64>,
    /// Sessions the samples came from.
    pub sessions: u32,
    /// A weight class it behaves like, when that is clearly off its weight.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_class: Option<String>,
}

/// The class weight (1, 2 or 3) nearest `cost`.
pub fn nearest_class(cost: f64) -> f64 {
    cost.round().clamp(placement::LIGHT, placement::HEAVY)
}

/// A better weight for a project of `weight` seen to cost `observed` over `sessions` sessions,
/// when the evidence says so.
pub fn suggestion(weight: f64, observed: f64, sessions: u32) -> Option<f64> {
    let class = nearest_class(observed);
    (sessions >= MIN_SESSIONS
        && placement::class_name(class) != placement::class_name(weight)
        && (observed - weight).abs() >= MIN_GAP)
        .then_some(class)
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    })
}

/// The weight samples and suggestions in `fleet.db`. Cheap to clone.
#[derive(Clone)]
pub struct WeightStore {
    conn: Arc<Mutex<Connection>>,
}

impl WeightStore {
    pub fn open(db: &Path) -> anyhow::Result<WeightStore> {
        if let Some(parent) = db.parent() {
            crate::fsutil::create_private_dir(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(db)
            .with_context(|| format!("create {}", db.display()))?;
        let conn = Connection::open(db).with_context(|| format!("open {}", db.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS weight_samples (
                 project TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 machine TEXT NOT NULL,
                 at INTEGER NOT NULL,
                 cost REAL NOT NULL
             );
             CREATE INDEX IF NOT EXISTS weight_samples_project ON weight_samples (project, at);
             CREATE TABLE IF NOT EXISTS weight_suggestions (
                 project TEXT PRIMARY KEY,
                 weight REAL NOT NULL,
                 observed REAL NOT NULL,
                 suggested REAL NOT NULL,
                 sessions INTEGER NOT NULL,
                 at INTEGER NOT NULL
             );",
        )?;
        Ok(WeightStore {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record `samples` from `machine` at `now_ms`, drop old ones, and bring the suggestions of
    /// the projects sampled up to date against `weights`.
    pub fn record(
        &self,
        machine: &str,
        samples: &[Sample],
        weights: &Weights,
        now_ms: u64,
    ) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cutoff = now_ms.saturating_sub(KEEP_SAMPLES.as_millis() as u64) as i64;
        tx.execute("DELETE FROM weight_samples WHERE at < ?1", [cutoff])?;
        for s in samples {
            tx.execute(
                "INSERT INTO weight_samples (project, session_id, machine, at, cost) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![s.project, s.session_id, machine, now_ms as i64, s.cost],
            )?;
        }
        let mut projects: Vec<&str> = samples.iter().map(|s| s.project.as_str()).collect();
        projects.sort_unstable();
        projects.dedup();
        for p in projects {
            tx.execute(
                "DELETE FROM weight_samples WHERE project = ?1 AND rowid NOT IN \
                 (SELECT rowid FROM weight_samples WHERE project = ?1 ORDER BY at DESC LIMIT ?2)",
                params![p, MAX_SAMPLES_PER_PROJECT],
            )?;
            let (observed, sessions) = observed_in(&tx, p)?;
            let weight = weights.get(p).copied().unwrap_or(placement::MEDIUM);
            match observed.and_then(|o| suggestion(weight, o, sessions).map(|s| (o, s))) {
                Some((o, s)) => tx.execute(
                    "INSERT INTO weight_suggestions (project, weight, observed, suggested, sessions, at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(project) DO UPDATE SET \
                     weight = ?2, observed = ?3, suggested = ?4, sessions = ?5, at = ?6",
                    params![p, weight, o, s, sessions, now_ms as i64],
                )?,
                None => tx.execute("DELETE FROM weight_suggestions WHERE project = ?1", [p])?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    /// Every project with a weight or samples: its weight, what it is seen to cost, and a
    /// suggestion when one stands against today's `weights`.
    pub fn rows(&self, weights: &Weights) -> anyhow::Result<Vec<WeightRow>> {
        let conn = self.conn();
        let mut names: Vec<String> = weights.keys().cloned().collect();
        {
            let mut st = conn.prepare("SELECT DISTINCT project FROM weight_samples")?;
            let more = st.query_map([], |r| r.get::<_, String>(0))?;
            for p in more {
                let p = p?;
                if !names.contains(&p) {
                    names.push(p);
                }
            }
        }
        names.sort();
        let mut out = Vec::new();
        for p in names {
            let (observed, sessions) = observed_in(&conn, &p)?;
            let configured = weights.get(&p).copied();
            let weight = configured.unwrap_or(placement::MEDIUM);
            let suggested = observed.and_then(|o| suggestion(weight, o, sessions));
            out.push(WeightRow {
                class: ProjectWeight(weight).label(),
                project: p,
                weight,
                configured: configured.is_some(),
                observed,
                sessions,
                suggested,
                suggested_class: suggested.map(|s| ProjectWeight(s).label()),
            });
        }
        Ok(out)
    }

    /// The suggestions recorded so far, by project: `(suggested, observed, sessions)`.
    pub fn suggestions(&self) -> anyhow::Result<HashMap<String, (f64, f64, u32)>> {
        let conn = self.conn();
        let mut st =
            conn.prepare("SELECT project, suggested, observed, sessions FROM weight_suggestions")?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? as u32),
            ))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// The median cost of `project`'s samples and how many sessions they came from.
fn observed_in(conn: &Connection, project: &str) -> anyhow::Result<(Option<f64>, u32)> {
    let mut st = conn.prepare("SELECT cost FROM weight_samples WHERE project = ?1")?;
    let costs: Vec<f64> = st
        .query_map([project], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let sessions: i64 = conn.query_row(
        "SELECT COUNT(DISTINCT session_id) FROM weight_samples WHERE project = ?1",
        [project],
        |r| r.get(0),
    )?;
    Ok((median(costs), sessions as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_classes_and_numbers_and_ignores_the_rest() {
        let w = parse(
            "port = 3460\n[fleet]\nenabled = true\n[fleet.weights]\n\"mobile-app\" = \"heavy\"\n\
             \"acme/report-tool\" = 2\npooltime = \"light\"\nodd = 1.5\n",
        )
        .unwrap();
        assert_eq!(w["mobile-app"], 3.0);
        assert_eq!(w["acme/report-tool"], 2.0);
        assert_eq!(w["pooltime"], 1.0);
        assert_eq!(w["odd"], 1.5);
        assert!(parse("[fleet.weights]\nx = \"huge\"\n").is_err());
        assert!(parse("[fleet.weights]\nx = 0\n").is_err());
        assert!(parse("[fleet.weights]\nx = 11\n").is_err());
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn start_on_is_written_in_place_and_read_again() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::under(d.path());
        // No file yet, a [fleet] with other keys, and only [fleet.weights].
        for before in [
            "",
            "# mine\nport = 3460\n[fleet]\nenabled = true # on\n",
            "[fleet.weights]\napp = \"heavy\"\n",
        ] {
            std::fs::write(&paths.config, before).unwrap();
            let mut f = WeightsFile::new(Some(paths.config.clone()), parse(before).unwrap());
            assert_eq!(f.start_on(), StartOn::Remote);
            for on in [StartOn::Local, StartOn::Any, StartOn::Remote] {
                write_start_on(&paths, on).unwrap();
                f.forget();
                assert!(f.current().1, "{before:?} {on:?}");
                assert_eq!(f.start_on(), on);
            }
            let text = std::fs::read_to_string(&paths.config).unwrap();
            for line in before.lines() {
                assert!(text.contains(line), "{line:?} kept in {text:?}");
            }
            assert_eq!(parse(&text).unwrap(), parse(before).unwrap());
        }
        assert!(parse("[fleet]\nstart_on = \"moon\"\n").is_err());
    }

    #[test]
    fn rereads_the_file_when_it_changes_and_keeps_the_last_on_a_bad_one() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("config.toml");
        std::fs::write(&path, "[fleet.weights]\napp = \"heavy\"\n").unwrap();
        let mut f = WeightsFile::new(Some(path.clone()), Weights::from([("app".into(), 3.0)]));
        assert_eq!(f.current(), (&Weights::from([("app".into(), 3.0)]), false));
        let bump = |secs: u64| {
            let t = SystemTime::now() + std::time::Duration::from_secs(secs);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        std::fs::write(&path, "[fleet.weights]\napp = \"light\"\n").unwrap();
        bump(10);
        let (w, changed) = f.current();
        assert!(changed);
        assert_eq!(w["app"], 1.0);
        std::fs::write(&path, "[fleet.weights]\napp = \"nope\"\n").unwrap();
        bump(20);
        assert_eq!(
            f.current().0["app"],
            1.0,
            "a bad file keeps the last weights"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(f.current().0.is_empty(), "no file: no weights");
        let mut none = WeightsFile::new(None, Weights::from([("x".into(), 2.0)]));
        assert_eq!(none.current().0["x"], 2.0);
    }

    use crate::fleet::proto::{Load, Repo, SessionInfo, SessionState};

    fn machine(load1: f64, mem_free: f64, sessions: &[(&str, &str)]) -> MachineReport {
        MachineReport {
            capacity: Some(12),
            load: Load {
                cores: 12,
                load1: Some(load1),
                mem_free: Some(mem_free),
                ..Load::default()
            },
            repos: ["app", "web"]
                .map(|n| Repo {
                    name: n.into(),
                    path: format!("/r/{n}"),
                    project: Some(format!("acme/{n}")),
                })
                .to_vec(),
            sessions: sessions
                .iter()
                .map(|(id, repo)| SessionInfo {
                    session_id: (*id).into(),
                    state: SessionState::Working,
                    cwd: format!("/r/{repo}/.claude/worktrees/{id}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn samples_split_the_machine_by_current_weights() {
        let w = Weights::from([("app".into(), 3.0)]);
        // Load 6/12 (0.5) beats memory used (0.25): 6 units among a heavy and a medium session.
        let r = machine(6.0, 0.75, &[("s1", "app"), ("s2", "web")]);
        let got = samples(&w, &r, &|_| false);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].project, "app");
        assert!((got[0].cost - 3.6).abs() < 1e-9, "{got:?}");
        assert_eq!(
            got[1].project, "web",
            "by its repo name when no weight names it"
        );
        assert!((got[1].cost - 2.4).abs() < 1e-9);
        // Keyed as configured: by GitHub project.
        let w = Weights::from([("acme/web".into(), 1.0)]);
        assert_eq!(samples(&w, &r, &|_| false)[1].project, "acme/web");
        // A light session says nothing of its project on a light machine, where it doesn't build.
        let light = |s: &SessionInfo| s.session_id == "s1";
        assert_eq!(samples(&w, &r, &light).len(), 2);
        let mut small = r.clone();
        small.role = Some(crate::fleet::proto::MachineRole::Light);
        let got = samples(&w, &small, &light);
        assert_eq!((got.len(), got[0].session_id.as_str()), (1, "s2"));
        // Nothing working, or no load reading: no samples.
        assert!(samples(&w, &machine(6.0, 0.5, &[]), &|_| false).is_empty());
        let mut unknown = machine(6.0, 0.5, &[("s1", "app")]);
        unknown.load.load1 = None;
        assert!(samples(&w, &unknown, &|_| false).is_empty());
    }

    #[test]
    fn suggestions_need_enough_sessions_and_a_clear_gap() {
        assert_eq!(suggestion(2.0, 3.1, 5), Some(3.0));
        assert_eq!(suggestion(2.0, 3.1, 4), None, "too few sessions");
        assert_eq!(suggestion(2.0, 2.6, 9), None, "within its class");
        assert_eq!(suggestion(3.0, 0.9, 9), Some(1.0));
        assert_eq!(suggestion(1.0, 9.0, 9), Some(3.0), "capped at heavy");
        assert_eq!(nearest_class(0.1), 1.0);
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
        assert_eq!(median(vec![]), None);
    }

    #[test]
    fn the_store_keeps_samples_and_suggests_until_the_weight_fits() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let store = WeightStore::open(&db).unwrap();
        let w = Weights::new();
        let t0 = 1_800_000_000_000u64;
        // `web` (medium by default) keeps costing about 3 over six sessions.
        for i in 0..6u64 {
            let s = Sample {
                project: "web".into(),
                session_id: format!("s{i}"),
                cost: 3.0 + (i as f64) * 0.05,
            };
            store.record("mini-a", &[s], &w, t0 + i * 60_000).unwrap();
        }
        let rows = store.rows(&w).unwrap();
        assert_eq!(rows.len(), 1);
        let web = &rows[0];
        assert_eq!((web.weight, web.configured, web.sessions), (2.0, false, 6));
        assert!((web.observed.unwrap() - 3.125).abs() < 1e-9);
        assert_eq!(web.suggested, Some(3.0));
        assert_eq!(web.suggested_class.as_deref(), Some("heavy"));
        assert!(store.suggestions().unwrap().contains_key("web"));

        // Applied: no suggestion any more; a configured project without samples is listed too.
        let applied = Weights::from([("web".into(), 3.0), ("app".into(), 1.0)]);
        let rows = store.rows(&applied).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.project.as_str()).collect::<Vec<_>>(),
            ["app", "web"]
        );
        assert!(rows.iter().all(|r| r.suggested.is_none()));
        assert_eq!(rows[0].observed, None);
        let more = Sample {
            project: "web".into(),
            session_id: "s9".into(),
            cost: 3.0,
        };
        store
            .record("mini-a", &[more], &applied, t0 + 600_000)
            .unwrap();
        assert!(
            store.suggestions().unwrap().is_empty(),
            "recorded against the new weight"
        );

        // A week later the old samples are gone; it survives a reopen.
        let late = t0 + KEEP_SAMPLES.as_millis() as u64 + 700_000;
        let fresh = Sample {
            project: "web".into(),
            session_id: "s10".into(),
            cost: 1.0,
        };
        let store = WeightStore::open(&db).unwrap();
        store.record("mini-a", &[fresh], &applied, late).unwrap();
        let web = store.rows(&applied).unwrap().pop().unwrap();
        assert_eq!((web.sessions, web.observed), (1, Some(1.0)));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn write_sets_and_clears_one_weight_keeping_the_rest() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::under(d.path());
        std::fs::create_dir_all(d.path()).unwrap();
        std::fs::write(
            &paths.config,
            "port = 3999\n[fleet.weights]\nweb = \"light\"\n",
        )
        .unwrap();
        write(&paths, "app", Some(ProjectWeight(3.0))).unwrap();
        let text = std::fs::read_to_string(&paths.config).unwrap();
        let w = parse(&text).unwrap();
        assert_eq!((w["app"], w["web"]), (3.0, 1.0));
        assert!(text.contains("port = 3999"));
        write(&paths, "web", None).unwrap();
        let w = parse(&std::fs::read_to_string(&paths.config).unwrap()).unwrap();
        assert!(!w.contains_key("web"));
        assert!(write(&paths, " ", None).is_err());
    }

    #[test]
    fn write_keeps_comments_order_and_unknown_keys() {
        let d = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths::under(d.path());
        std::fs::create_dir_all(d.path()).unwrap();
        let before = "# my pool\nport = 3999 # not the default\nsome_future_key = \"kept\"\n\n\
                      [fleet]\nenabled = true\n\n[fleet.weights]\n# heavy KMP app\nweb = \"light\"\n";
        std::fs::write(&paths.config, before).unwrap();
        write(&paths, "acme/app", Some(ProjectWeight(3.0))).unwrap();
        write(&paths, "odd", Some(ProjectWeight(1.5))).unwrap();
        let text = std::fs::read_to_string(&paths.config).unwrap();
        assert!(
            text.starts_with(
                "# my pool\nport = 3999 # not the default\nsome_future_key = \"kept\"\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("# heavy KMP app\nweb = \"light\"\n"),
            "{text}"
        );
        assert!(text.contains("\"acme/app\" = \"heavy\""), "{text}");
        assert!(text.contains("odd = 1.5"), "{text}");
        assert!(
            !text.contains("five_hour_exp"),
            "no defaults written: {text}"
        );
        write(&paths, "web", None).unwrap();
        let text = std::fs::read_to_string(&paths.config).unwrap();
        assert!(!text.contains("web ="), "{text}");
        assert!(text.contains("enabled = true"));
        // No file yet: just the table.
        let fresh = edit_weights("", "app", Some(ProjectWeight(2.0))).unwrap();
        assert_eq!(parse(&fresh).unwrap()["app"], 2.0);
        assert!(!fresh.contains("[fleet]\n"), "implicit parent: {fresh}");
    }
}
