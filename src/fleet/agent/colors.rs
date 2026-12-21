//! Default session colours by project (`[colors]` in `agent.toml`): a repo, by its git remote
//! (`github.com/acme/app`), or a folder.
//!
//! A repo is the same on every machine wherever it is checked out; a folder is only right where
//! the machines keep it at the same place. So a repo's folder given to `--project-color` is
//! stored as its repo ([`parse_project_color`]).
//!
//! A session the agent sees for the first time without a colour gets the colour of the deepest
//! configured project its working folder (or project folder) is in, the way `/color NAME` sets
//! it: `color` in the job's `state.json`. That is done once per session: a colour the session
//! already has is never replaced, and a session the user resets (`/color default`) is not
//! coloured again. Which sessions were handled is kept, bounded, in `session-colors.json` in
//! the agent's folder, so a restart does not colour them again either.
//!
//! With config sync through the fleet server the folders are the same on every machine
//! (`config/project-colors.json` in the bundle, home paths marked), and a running agent picks
//! up a change to `[colors]` (its own or a synced one) within a pass.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::fleet::proto::SessionInfo;
use crate::fsutil::atomic_write;

/// The colours `/color` takes.
pub const COLORS: [&str; 8] = [
    "red", "blue", "green", "yellow", "purple", "orange", "pink", "cyan",
];

/// How many handled sessions are remembered (the oldest are forgotten first).
const KEEP: usize = 5000;
const FILE: &str = "session-colors.json";

/// `name` as one of [`COLORS`] (any case), else `None`.
pub fn color_name(name: &str) -> Option<&'static str> {
    let name = name.trim();
    COLORS
        .iter()
        .copied()
        .find(|c| c.eq_ignore_ascii_case(name))
}

/// A folder as the rules compare it: `~` expanded, and resolved (symlinks, `..`) when it exists.
pub fn resolve_dir(dir: &str) -> PathBuf {
    let p = super::config::expand_home(dir.trim());
    std::fs::canonicalize(&p).unwrap_or(p)
}

/// The repo `s` names by its git remote, as `host/owner/repo` (`github.com/acme/app`, or a remote
/// URL); `None` for a folder.
fn repo_name(s: &str) -> Option<String> {
    let s = s.trim();
    let url = if s.contains("://") || (s.contains('@') && s.contains(':')) {
        s.to_owned()
    } else {
        // A host, then at least an owner and a repo; `/x`, `~/x`, `./x` and `a/b` are folders.
        let (host, rest) = s.split_once('/')?;
        let hostlike = host.contains('.') && !host.starts_with('.') && !host.ends_with('.');
        if !hostlike || !rest.contains('/') {
            return None;
        }
        format!("https://{s}")
    };
    super::sync::normalize_remote(&url)
}

/// `git <args>` in `dir`, its output trimmed; `None` when it fails or says nothing.
fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let o = crate::fleet::git::git(dir, args).ok()?;
    let text = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    (o.status.success() && !text.is_empty()).then_some(text)
}

/// Folder → the repos around it, innermost first: each one's name ([`repo_name`]) by `origin` and
/// its top folder (a worktree's own). Kept for a pass, so each folder asks git once.
type Repos = HashMap<PathBuf, Vec<(String, PathBuf)>>;

/// The repos `dir` is in ([`Repos`]): a submodule's or nested clone's own, then the ones around
/// it. One with no `origin`, or one whose name can't be told from a folder in `[colors]` (an ssh
/// alias, a host without a dot), is left out: its folder is what names it.
fn repos_around(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut at = std::fs::canonicalize(dir).ok();
    while let Some(d) = at {
        let Some(top) = git_line(&d, &["rev-parse", "--show-toplevel"])
            .and_then(|t| std::fs::canonicalize(t).ok())
        else {
            break;
        };
        // `core.worktree` can put a repo's top folder below or beside the folder asked about:
        // going on from there might never end.
        if !d.starts_with(&top) {
            break;
        }
        let name = git_line(&d, &["config", "--get", "remote.origin.url"])
            .and_then(|o| super::sync::normalize_remote(&o))
            .filter(|n| repo_name(n).as_ref() == Some(n));
        at = top.parent().map(Path::to_owned);
        if let Some(name) = name {
            found.push((name, top));
        }
    }
    found
}

/// `PROJECT=COLOR` from `pooltime agent set --project-color`, the colour checked. A repo (its
/// remote, or the folder it is checked out in) is kept by its remote, any other folder resolved.
/// The last `=` splits, so a folder may contain one.
pub fn parse_project_color(s: &str) -> anyhow::Result<(String, &'static str)> {
    let Some((dir, color)) = s.rsplit_once('=') else {
        anyhow::bail!("--project-color {s}: expected PROJECT=COLOR");
    };
    if dir.trim().is_empty() {
        anyhow::bail!("--project-color {s}: name a repo or a folder");
    }
    let Some(color) = color_name(color) else {
        anyhow::bail!(
            "--project-color {s}: unknown colour {color:?} (one of {})",
            COLORS.join(", ")
        );
    };
    if let Some(repo) = repo_name(dir) {
        // Stored, it must read back as the same repo.
        if repo_name(&repo).as_ref() != Some(&repo) {
            anyhow::bail!(
                "--project-color {s}: that remote has no full host name; give the repo's folder"
            );
        }
        return Ok((repo, color));
    }
    let dir = resolve_dir(dir);
    let project = repos_around(&dir)
        .into_iter()
        .find(|(_, top)| resolve_dir(&top.to_string_lossy()) == dir)
        .map_or_else(|| dir.to_string_lossy().into_owned(), |(repo, _)| repo);
    Ok((project, color))
}

/// `[colors]` as the sync bundle holds it: a JSON object of folder → colour, sorted, with
/// this machine's home swapped for [`super::share::HOME_MARK`]; entries with an unknown colour
/// left out.
pub fn to_shared(colors: &BTreeMap<String, String>, home: &str) -> Vec<u8> {
    let shared: BTreeMap<String, &str> = colors
        .iter()
        .filter(|(d, _)| !d.trim().is_empty())
        .filter_map(|(d, c)| Some((super::share::mark_home(d, home), color_name(c)?)))
        .collect();
    let text = serde_json::to_string_pretty(&shared).unwrap_or_else(|_| "{}".into());
    (text + "\n").into_bytes()
}

/// The bundle's colours as `[colors]` here: home paths this machine's, unknown colours left
/// out.
pub fn from_shared(body: &[u8], home: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let text = std::str::from_utf8(body).context("not UTF-8")?;
    let v: BTreeMap<String, serde_json::Value> =
        serde_json::from_str(text).context("shared colours are not a JSON object")?;
    Ok(v.into_iter()
        .filter_map(|(d, c)| {
            let c = color_name(c.as_str()?)?;
            let d = d.replace(super::share::HOME_MARK, home);
            (!d.trim().is_empty()).then(|| (d, c.to_owned()))
        })
        .collect())
}

/// The configured projects and their colours.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Rules {
    folders: Vec<(PathBuf, &'static str)>,
    /// By [`repo_name`].
    repos: HashMap<String, &'static str>,
}

impl Rules {
    /// From `[colors]`; an entry with an unknown colour or no folder is skipped with a warning.
    pub fn new(colors: &BTreeMap<String, String>) -> Rules {
        let mut rules = Rules::default();
        for (project, color) in colors {
            match (color_name(color), project.trim().is_empty()) {
                (Some(c), false) => match repo_name(project) {
                    Some(repo) => {
                        rules.repos.insert(repo, c);
                    }
                    None => rules.folders.push((resolve_dir(project), c)),
                },
                _ => tracing::warn!("[colors]: ignoring {project:?} = {color:?}"),
            }
        }
        rules
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn len(&self) -> usize {
        self.folders.len() + self.repos.len()
    }

    /// The colour of the deepest project any of `paths` is in: a folder it is (or is under),
    /// compared by whole path components, as given and resolved, or a repo it is in, which
    /// counts as deep as its top folder and wins over that folder itself. Asks git only when a
    /// repo is configured.
    fn color_for(&self, paths: &[&str], repos: &mut Repos) -> Option<&'static str> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        for p in paths.iter().filter(|p| !p.is_empty()) {
            let p = PathBuf::from(p);
            if let Ok(real) = std::fs::canonicalize(&p) {
                candidates.push(real);
            }
            candidates.push(p);
        }
        candidates.sort();
        candidates.dedup();
        let depth = |p: &Path| p.components().count();
        let folder = self
            .folders
            .iter()
            .filter(|(dir, _)| candidates.iter().any(|p| p.starts_with(dir)))
            .map(|(dir, c)| (depth(dir), *c))
            .max_by_key(|(d, _)| *d);
        let mut repo: Option<(usize, &'static str)> = None;
        for p in candidates.iter().filter(|_| !self.repos.is_empty()) {
            let around = repos.entry(p.clone()).or_insert_with(|| repos_around(p));
            for (name, top) in around.iter() {
                if let Some(c) = self.repos.get(name) {
                    if repo.is_none_or(|(d, _)| depth(top) > d) {
                        repo = Some((depth(top), *c));
                    }
                }
            }
        }
        match (folder, repo) {
            (Some(f), Some(r)) if f.0 > r.0 => Some(f.1),
            (_, Some(r)) => Some(r.1),
            (f, None) => f.map(|(_, c)| c),
        }
    }
}

fn stamp(file: &Path) -> Option<(Option<std::time::SystemTime>, u64)> {
    let m = std::fs::metadata(file).ok()?;
    Some((m.modified().ok(), m.len()))
}

/// Default colours being applied: the rules, and the sessions already handled.
pub struct Painter {
    rules: Rules,
    file: PathBuf,
    /// `agent.toml`, and its (mtime, size) when the rules were last read from it.
    config: PathBuf,
    config_stamp: Option<(Option<std::time::SystemTime>, u64)>,
    /// Session id → when it was handled (unix ms): coloured here, or seen with a colour.
    handled: HashMap<String, u64>,
    /// Sessions seen without a colour and in no configured project (the rules don't change while the
    /// agent runs, so they are not checked again).
    unmatched: HashSet<String>,
}

impl Painter {
    /// The rules of `colors`, remembering in `state_dir` (the agent's folder).
    pub fn new(colors: &BTreeMap<String, String>, state_dir: &Path) -> Painter {
        let file = state_dir.join(FILE);
        let handled = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let config = super::config::AgentConfig::path(state_dir);
        Painter {
            rules: Rules::new(colors),
            file,
            config_stamp: stamp(&config),
            config,
            handled,
            unmatched: HashSet::new(),
        }
    }

    /// Take up a changed `[colors]` in `agent.toml` (`pooltime agent set --project-color`, or
    /// a synced change) without a restart.
    fn refresh(&mut self) {
        let now = stamp(&self.config);
        if now.is_none() || now == self.config_stamp {
            return;
        }
        self.config_stamp = now;
        let Some(dir) = self.config.parent() else {
            return;
        };
        match super::config::AgentConfig::load(dir) {
            Ok(cfg) => {
                let rules = Rules::new(&cfg.colors);
                if rules != self.rules {
                    tracing::info!("default colours changed: {} projects", rules.len());
                    self.rules = rules;
                    self.unmatched.clear();
                }
            }
            Err(e) => tracing::debug!("default colours: {e:#}"),
        }
    }

    /// Colour the sessions in `sessions` that need it, in their own profile's folder
    /// (`dir_of(profile id)`), and show the colour in `sessions` at once. Never fails: a session
    /// whose file can't be written now is tried again next time.
    pub fn apply(
        &mut self,
        sessions: &mut [SessionInfo],
        dir_of: impl Fn(Option<&str>) -> Option<PathBuf>,
        now_ms: u64,
    ) {
        self.refresh();
        if self.rules.is_empty() {
            return;
        }
        let before = self.handled.len();
        let mut changed = false;
        let mut repos = Repos::new();
        for s in sessions.iter_mut() {
            // A degraded row couldn't read state.json: its colour is unknown.
            if s.degraded
                || s.session_id.is_empty()
                || self.handled.contains_key(&s.session_id)
                || self.unmatched.contains(&s.session_id)
            {
                continue;
            }
            if s.color.is_some() {
                self.handled.insert(s.session_id.clone(), now_ms);
                continue;
            }
            let Some(color) = self.rules.color_for(&[&s.cwd, &s.project_dir], &mut repos) else {
                // Which repo a folder that isn't there is in can't be told yet: look again later.
                if ![&s.cwd, &s.project_dir]
                    .iter()
                    .any(|d| Path::new(d).is_dir())
                {
                    continue;
                }
                if self.unmatched.len() >= KEEP {
                    self.unmatched.clear();
                }
                self.unmatched.insert(s.session_id.clone());
                continue;
            };
            let Some(dir) = dir_of(s.profile.as_deref()) else {
                continue;
            };
            match crate::fleet::claude::jobfiles::set_color_if_unset(&dir, &s.job_id, color) {
                Ok(written) => {
                    if written {
                        tracing::info!(session = %s.session_id, color, "default colour set");
                        s.color = Some(color.to_owned());
                    }
                    self.handled.insert(s.session_id.clone(), now_ms);
                    changed = true;
                }
                Err(e) => tracing::debug!(session = %s.session_id, "default colour: {e:#}"),
            }
        }
        if changed || self.handled.len() != before {
            self.trim();
            if let Err(e) = self.save() {
                tracing::warn!("default colours: {e:#}");
            }
        }
    }

    /// Forget the oldest handled sessions past [`KEEP`].
    fn trim(&mut self) {
        if self.handled.len() <= KEEP {
            return;
        }
        let mut by_age: Vec<(u64, String)> =
            self.handled.drain().map(|(id, at)| (at, id)).collect();
        by_age.sort_unstable_by(|a, b| b.cmp(a));
        by_age.truncate(KEEP);
        self.handled = by_age.into_iter().map(|(at, id)| (id, at)).collect();
    }

    fn save(&self) -> anyhow::Result<()> {
        let bytes = serde_json::to_vec(&self.handled)?;
        atomic_write(&self.file, &bytes, 0o600)
            .with_context(|| format!("write {}", self.file.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn rules(pairs: &[(&Path, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(d, c)| (d.to_string_lossy().into_owned(), (*c).to_owned()))
            .collect()
    }

    /// A config dir with job `job` whose state.json is `state`.
    fn job(config: &Path, job: &str, state: Value) {
        let d = config.join("jobs").join(job);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("state.json"), state.to_string()).unwrap();
    }

    fn color_of(config: &Path, job: &str) -> Value {
        let text = std::fs::read_to_string(config.join("jobs").join(job).join("state.json"));
        serde_json::from_str::<Value>(&text.unwrap()).unwrap()["color"].clone()
    }

    fn session(sid: &str, job: &str, cwd: &Path, profile: &str) -> SessionInfo {
        let cwd = cwd.to_string_lossy().into_owned();
        SessionInfo {
            session_id: sid.into(),
            job_id: job.into(),
            project_dir: cwd.clone(),
            cwd,
            profile: Some(profile.into()),
            ..Default::default()
        }
    }

    #[test]
    fn colour_names_are_checked() {
        for c in COLORS {
            assert_eq!(color_name(c), Some(c));
        }
        assert_eq!(color_name(" Blue "), Some("blue"));
        for bad in ["", "default", "mauve", "reds", "#ff0000"] {
            assert_eq!(color_name(bad), None, "{bad}");
        }
        assert!(parse_project_color("/x/app=mauve").is_err());
        assert!(parse_project_color("/x/app").is_err());
        assert!(parse_project_color("=red").is_err());
        assert_eq!(
            parse_project_color("/x/a=b=Pink").unwrap(),
            ("/x/a=b".into(), "pink")
        );
    }

    #[test]
    fn tilde_is_expanded() {
        let home = crate::config::home_dir().unwrap();
        let (dir, c) = parse_project_color("~/git/example-app=green").unwrap();
        assert_eq!(
            PathBuf::from(dir),
            resolve_dir(&home.join("git/example-app").to_string_lossy())
        );
        assert_eq!(c, "green");
    }

    #[test]
    fn the_deepest_folder_wins_and_worktrees_count_by_their_path() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path().canonicalize().unwrap();
        let app = r.join("example-app");
        let web = app.join("web");
        let wt = app.join(".claude/worktrees/x");
        let other = r.join("example-app-2");
        for d in [&web, &wt, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let rules = Rules::new(&rules(&[(&r, "yellow"), (&app, "green"), (&web, "cyan")]));
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(
            rules.color_for(&[&s(&app)], &mut Repos::new()),
            Some("green")
        );
        assert_eq!(
            rules.color_for(&[&s(&wt)], &mut Repos::new()),
            Some("green"),
            "worktree"
        );
        assert_eq!(
            rules.color_for(&[&s(&web.join("src"))], &mut Repos::new()),
            Some("cyan")
        );
        // `example-app-2` is not under `example-app`: whole components only.
        assert_eq!(
            rules.color_for(&[&s(&other)], &mut Repos::new()),
            Some("yellow")
        );
        assert_eq!(rules.color_for(&["/elsewhere"], &mut Repos::new()), None);
        assert_eq!(rules.color_for(&["", ""], &mut Repos::new()), None);
        // Either the working folder or the project folder may match; the deepest wins.
        assert_eq!(
            rules.color_for(&[&s(&wt), &s(&web)], &mut Repos::new()),
            Some("cyan")
        );
        // Through a symlink, by where it points.
        let link = r.join("link");
        std::os::unix::fs::symlink(&web, &link).unwrap();
        assert_eq!(
            rules.color_for(&[&s(&link)], &mut Repos::new()),
            Some("cyan")
        );
        // A bad entry is skipped, the others kept.
        let mut m = rules_map_with_bad(&app);
        m.insert(s(&web), "Cyan".into());
        let rules = Rules::new(&m);
        assert_eq!(
            rules.color_for(&[&s(&web)], &mut Repos::new()),
            Some("cyan")
        );
        assert_eq!(rules.color_for(&[&s(&app)], &mut Repos::new()), None);
    }

    /// A checkout of `github.com/acme/app` at `dir`.
    fn checkout(dir: &Path) {
        clone_of(dir, "git@github.com:Acme/App.git");
    }

    fn clone_of(dir: &Path, origin: &str) {
        std::fs::create_dir_all(dir).unwrap();
        for args in [&["init", "-q"][..], &["remote", "add", "origin", origin]] {
            let o = crate::fleet::git::git(dir, args).unwrap();
            assert!(o.status.success(), "{o:?}");
        }
    }

    #[test]
    fn a_repo_is_named_by_its_remote_not_its_folder() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("app");
        checkout(&app);
        let named = |s: String| parse_project_color(&s).unwrap().0;
        for s in [
            format!("{}=blue", app.display()),
            "github.com/Acme/App=blue".into(),
            "https://github.com/acme/app.git=blue".into(),
            "git@github.com:acme/app.git=blue".into(),
        ] {
            assert_eq!(named(s), "github.com/acme/app");
        }
        // A folder inside the repo stays a folder.
        let web = app.join("web");
        std::fs::create_dir_all(&web).unwrap();
        assert_eq!(
            PathBuf::from(named(format!("{}=blue", web.display()))),
            web.canonicalize().unwrap()
        );
        assert!(parse_project_color("git@github-work:acme/app=green").is_err());
        for folder in ["/x/github.com/a/b", "~/git/app", "../a/b", "git/a/b", "x"] {
            assert_eq!(repo_name(folder), None, "{folder}");
        }
    }

    /// What is stored must be read back as what it was: a remote that would read as a folder
    /// (an ssh alias, a host without a dot) keeps the repo's folder, which still colours it.
    #[test]
    fn a_repo_whose_remote_cannot_name_it_is_kept_by_its_folder() {
        let root = tempfile::tempdir().unwrap();
        for (i, origin) in [
            "git@github-work:acme/app.git",
            "http://localhost:3000/acme/app",
            "git@git.example.com:app.git",
        ]
        .iter()
        .enumerate()
        {
            let app = root.path().canonicalize().unwrap().join(format!("app{i}"));
            clone_of(&app, origin);
            let (key, c) = parse_project_color(&format!("{}=green", app.display())).unwrap();
            assert_eq!(PathBuf::from(&key), app, "{origin}");
            let rules = Rules::new(&BTreeMap::from([(key, c.to_owned())]));
            let dir = app.to_string_lossy().into_owned();
            assert_eq!(rules.color_for(&[&dir], &mut Repos::new()), Some("green"));
        }
    }

    /// `core.worktree` below the repo's own folder: asked from the parent of its top folder, git
    /// answers the same top folder again.
    #[test]
    fn a_repo_whose_work_tree_is_elsewhere_ends_the_search() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().canonicalize().unwrap().join("app");
        checkout(&app);
        std::fs::create_dir_all(app.join("src")).unwrap();
        let o = crate::fleet::git::git(&app, &["config", "core.worktree", "../src"]).unwrap();
        assert!(o.status.success());
        assert!(repos_around(&app).is_empty());
        assert_eq!(repos_around(&app.join("src")).len(), 1);
    }

    #[test]
    fn a_repo_inside_another_takes_its_colour_unless_it_has_its_own() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().canonicalize().unwrap().join("app");
        checkout(&app);
        let (sub, bare) = (app.join("vendor/lib"), app.join("scratch"));
        clone_of(&sub, "git@github.com:acme/lib.git");
        std::fs::create_dir_all(&bare).unwrap();
        assert!(crate::fleet::git::git(&bare, &["init", "-q"])
            .unwrap()
            .status
            .success());
        let mut m = BTreeMap::from([("github.com/acme/app".to_owned(), "blue".to_owned())]);
        let color = |m: &BTreeMap<String, String>, p: &Path| {
            Rules::new(m).color_for(&[&p.to_string_lossy()], &mut Repos::new())
        };
        assert_eq!(color(&m, &sub), Some("blue"));
        assert_eq!(color(&m, &bare), Some("blue"));
        m.insert("github.com/acme/lib".into(), "pink".into());
        assert_eq!(color(&m, &sub), Some("pink"));
    }

    /// The laptop's `~/git/personal/app` and a mini's `~/git/app` are one project.
    #[test]
    fn a_repos_colour_applies_wherever_it_is_checked_out() {
        let root = tempfile::tempdir().unwrap();
        let r = root.path().canonicalize().unwrap();
        let app = r.join("somewhere/else");
        checkout(&app);
        let web = app.join("web");
        std::fs::create_dir_all(&web).unwrap();
        let mut m = rules(&[(&r, "yellow")]);
        m.insert("github.com/acme/app".into(), "blue".into());
        let s = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(
            Rules::new(&m).color_for(&[&s(&app)], &mut Repos::new()),
            Some("blue")
        );
        assert_eq!(
            Rules::new(&m).color_for(&[&s(&web)], &mut Repos::new()),
            Some("blue")
        );
        // Outside the repo the folder's colour still counts.
        assert_eq!(
            Rules::new(&m).color_for(&[&s(&r)], &mut Repos::new()),
            Some("yellow")
        );
        // A folder deeper than the repo's top wins.
        m.insert(s(&web), "cyan".into());
        assert_eq!(
            Rules::new(&m).color_for(&[&s(&web)], &mut Repos::new()),
            Some("cyan")
        );
        // It travels as it is: no home path in it.
        let shared = to_shared(&m, "/home/me");
        let back = from_shared(&shared, "/Users/me").unwrap();
        assert_eq!(back["github.com/acme/app"], "blue");
    }

    fn rules_map_with_bad(app: &Path) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert(app.to_string_lossy().into_owned(), "mauve".into());
        m.insert(String::new(), "red".into());
        m
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        state: PathBuf,
        repo: PathBuf,
        profiles: Vec<PathBuf>,
    }

    fn fixture() -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let r = tmp.path().canonicalize().unwrap();
        let repo = r.join("example-app");
        std::fs::create_dir_all(repo.join(".claude/worktrees/x")).unwrap();
        let profiles = vec![r.join("claude-a"), r.join("claude-b")];
        let state = r.join("fleet");
        std::fs::create_dir_all(&state).unwrap();
        Fixture {
            _tmp: tmp,
            state,
            repo,
            profiles,
        }
    }

    impl Fixture {
        fn painter(&self) -> Painter {
            Painter::new(&rules(&[(&self.repo, "green")]), &self.state)
        }

        fn dir_of(&self) -> impl Fn(Option<&str>) -> Option<PathBuf> + '_ {
            |p| match p {
                Some("a") => Some(self.profiles[0].clone()),
                Some("b") => Some(self.profiles[1].clone()),
                _ => None,
            }
        }
    }

    #[test]
    fn an_existing_colour_is_never_replaced() {
        let f = fixture();
        let a = &f.profiles[0];
        job(a, "j1", json!({"cwd": "x", "color": "red"}));
        let mut s = vec![session("s1", "j1", &f.repo, "a")];
        s[0].color = Some("red".into());
        f.painter().apply(&mut s, f.dir_of(), 1);
        assert_eq!(color_of(a, "j1"), "red");
        // Set between the listing and the write: still kept.
        job(a, "j2", json!({"cwd": "x", "color": "blue"}));
        let mut s = vec![session("s2", "j2", &f.repo, "a")];
        f.painter().apply(&mut s, f.dir_of(), 1);
        assert_eq!(color_of(a, "j2"), "blue");
        assert_eq!(s[0].color, None);
    }

    #[test]
    fn applied_once_and_not_again_after_a_reset_even_across_restarts() {
        let f = fixture();
        let a = &f.profiles[0];
        job(a, "j1", json!({"cwd": "x"}));
        let wt = f.repo.join(".claude/worktrees/x");
        let mut p = f.painter();
        let mut s = vec![session("s1", "j1", &wt, "a")];
        p.apply(&mut s, f.dir_of(), 1);
        assert_eq!(color_of(a, "j1"), "green");
        assert_eq!(s[0].color.as_deref(), Some("green"), "shown at once");
        // The user resets it (`/color default` leaves `color: null`).
        job(a, "j1", json!({"cwd": "x", "color": null}));
        let mut s = vec![session("s1", "j1", &wt, "a")];
        p.apply(&mut s, f.dir_of(), 2);
        assert_eq!(color_of(a, "j1"), Value::Null);
        // A restarted agent remembers too.
        f.painter().apply(&mut s, f.dir_of(), 3);
        assert_eq!(color_of(a, "j1"), Value::Null);
        // A session the user had coloured, then reset, is left alone as well.
        job(a, "j2", json!({"cwd": "x", "color": "pink"}));
        let mut s = vec![session("s2", "j2", &f.repo, "a")];
        s[0].color = Some("pink".into());
        p.apply(&mut s, f.dir_of(), 4);
        job(a, "j2", json!({"cwd": "x"}));
        s[0].color = None;
        p.apply(&mut s, f.dir_of(), 5);
        f.painter().apply(&mut s, f.dir_of(), 6);
        assert_eq!(color_of(a, "j2"), Value::Null);
    }

    #[test]
    fn a_session_outside_every_folder_or_unreadable_is_left_alone() {
        let f = fixture();
        let a = &f.profiles[0];
        job(a, "j1", json!({"cwd": "x"}));
        let mut s = vec![session("s1", "j1", Path::new("/elsewhere"), "a")];
        f.painter().apply(&mut s, f.dir_of(), 1);
        assert_eq!(color_of(a, "j1"), Value::Null);
        // No state.json yet: tried again on a later pass.
        let mut p = f.painter();
        let mut s = vec![session("s2", "j2", &f.repo, "a")];
        p.apply(&mut s, f.dir_of(), 1);
        job(a, "j2", json!({"cwd": "x"}));
        p.apply(&mut s, f.dir_of(), 2);
        assert_eq!(color_of(a, "j2"), "green");
        // Degraded rows (state.json unreadable) are skipped.
        job(a, "j3", json!({"cwd": "x"}));
        let mut s = vec![session("s3", "j3", &f.repo, "a")];
        s[0].degraded = true;
        p.apply(&mut s, f.dir_of(), 3);
        assert_eq!(color_of(a, "j3"), Value::Null);
        // No rules: nothing is read, written or remembered.
        let mut p = Painter::new(&BTreeMap::new(), &f.state);
        s[0].degraded = false;
        p.apply(&mut s, f.dir_of(), 4);
        assert_eq!(color_of(a, "j3"), Value::Null);
    }

    #[test]
    fn each_profile_is_coloured_in_its_own_folder() {
        let f = fixture();
        let (a, b) = (&f.profiles[0], &f.profiles[1]);
        // The same job id in both profiles.
        job(a, "j1", json!({"cwd": "x"}));
        job(b, "j1", json!({"cwd": "x", "color": "purple"}));
        job(b, "j2", json!({"cwd": "x"}));
        let mut s = vec![
            session("sa", "j1", &f.repo, "a"),
            session("sb", "j2", &f.repo, "b"),
        ];
        f.painter().apply(&mut s, f.dir_of(), 1);
        assert_eq!(color_of(a, "j1"), "green");
        assert_eq!(
            color_of(b, "j1"),
            "purple",
            "the other profile's job is untouched"
        );
        assert_eq!(color_of(b, "j2"), "green");
        // A session of an unknown profile is not written anywhere.
        job(a, "j3", json!({"cwd": "x"}));
        let mut s = vec![session("sc", "j3", &f.repo, "zzz")];
        f.painter().apply(&mut s, f.dir_of(), 2);
        assert_eq!(color_of(a, "j3"), Value::Null);
    }

    #[test]
    fn the_memory_is_bounded_keeping_the_newest() {
        let f = fixture();
        let mut p = f.painter();
        for i in 0..(KEEP as u64 + 10) {
            p.handled.insert(format!("s{i}"), i);
        }
        p.trim();
        assert_eq!(p.handled.len(), KEEP);
        assert!(!p.handled.contains_key("s0") && p.handled.contains_key("s5009"));
        p.save().unwrap();
        assert_eq!(f.painter().handled.len(), KEEP);
    }

    #[test]
    fn a_changed_agent_toml_is_taken_up_without_a_restart() {
        let f = fixture();
        let a = &f.profiles[0];
        let write_cfg = |colors: &[(&Path, &str)]| {
            let mut cfg: super::super::config::AgentConfig =
                toml::from_str("server = \"s\"\ntoken = \"t\"\nmachine = \"m\"\ncert = \"/c\"\n")
                    .unwrap();
            cfg.colors = rules(colors);
            cfg.save(&f.state).unwrap();
        };
        write_cfg(&[]);
        let mut p = Painter::new(&BTreeMap::new(), &f.state);
        job(a, "j1", json!({"cwd": "x"}));
        let mut s = vec![session("s1", "j1", &f.repo, "a")];
        p.apply(&mut s, f.dir_of(), 1);
        assert_eq!(color_of(a, "j1"), Value::Null);
        // Set (by hand or by a sync) while the agent runs.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_cfg(&[(&f.repo, "orange")]);
        p.apply(&mut s, f.dir_of(), 2);
        assert_eq!(color_of(a, "j1"), "orange");
    }
}
