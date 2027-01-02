//! Claude Code's workspace trust for the agent's repos. A session refuses to start in a folder
//! nobody accepted the trust prompt for; the state is
//! `projects[<absolute path>].hasTrustDialogAccepted` in the profile's `.claude.json`
//! (`~/.claude.json` for `~/.claude`, `D/.claude.json` for any other settings dir `D`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use serde_json::{Map, Value};

use super::config::AgentConfig;
use crate::claude_code::{patch_json_keys, Profile};
use crate::fsutil::{Busy, WriteOutcome};

const PROJECTS: &str = "projects";
const ACCEPTED: &str = "hasTrustDialogAccepted";
/// `.claude.json` holds credentials-adjacent state: a new one is private.
const NEW_FILE_MODE: u32 = 0o600;

/// The `.claude.json` of the profile whose settings dir is `dir`.
pub fn claude_json(dir: &Path, home: &Path) -> PathBuf {
    Profile::from_dir(dir, home).claude_json
}

/// Whether `repo` (an absolute path) is trusted in the profile `.claude.json` at `file`. A
/// missing or unreadable file trusts nothing.
pub fn is_trusted(file: &Path, repo: &Path) -> bool {
    let Ok(bytes) = std::fs::read(file) else {
        return false;
    };
    let Ok(Value::Object(top)) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    top.get(PROJECTS)
        .and_then(|p| p.get(repo.to_string_lossy().as_ref()))
        .and_then(|e| e.get(ACCEPTED))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Mark `repo` (an absolute path) trusted in the `.claude.json` at `file`, creating the file
/// (`{}`, mode 0600) when missing and keeping every other key and the rest of the project's
/// entry. Returns whether it changed anything. A file that isn't a JSON object, or whose
/// `projects` (or the repo's entry) isn't an object, is an error and stays as it was.
pub fn trust(file: &Path, repo: &Path) -> anyhow::Result<bool> {
    if !repo.is_absolute() {
        bail!("{} is not an absolute path", repo.display());
    }
    // A profile folder not made yet (Claude Code never ran in it): make it, private.
    if let Some(dir) = file.parent().filter(|d| !d.exists()) {
        crate::fleet::tls::create_private_dir(dir)?;
    }
    let key = repo.to_string_lossy().into_owned();
    let mut foreign = false;
    let out = patch_json_keys(file, NEW_FILE_MODE, &[PROJECTS], Busy::WRITE, |obj| {
        let projects = obj
            .entry(PROJECTS)
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(projects) = projects.as_object_mut() else {
            foreign = true;
            return false;
        };
        let entry = projects
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(entry) = entry.as_object_mut() else {
            foreign = true;
            return false;
        };
        if entry.get(ACCEPTED).and_then(Value::as_bool) == Some(true) {
            return false;
        }
        entry.insert(ACCEPTED.into(), Value::Bool(true));
        true
    })?;
    if foreign {
        bail!(
            "{}: `projects` or its entry for {key} is not an object; not changed",
            file.display()
        );
    }
    match out {
        WriteOutcome::Written => Ok(true),
        WriteOutcome::Unchanged => Ok(false),
        WriteOutcome::GaveUp => bail!(
            "{} kept changing (is Claude Code writing it?); try again",
            file.display()
        ),
    }
}

/// Mark each of `repos` (absolute paths) trusted in the `.claude.json` at `file`, in one write,
/// as [`trust`] does one: the repos newly trusted. Nothing is written when all already are.
/// `busy`: what it does while Claude Code is saving the file.
pub fn trust_all(file: &Path, repos: &[PathBuf], busy: Busy) -> anyhow::Result<Vec<PathBuf>> {
    let repos: Vec<&PathBuf> = repos.iter().filter(|r| r.is_absolute()).collect();
    if repos.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(dir) = file.parent().filter(|d| !d.exists()) {
        crate::fleet::tls::create_private_dir(dir)?;
    }
    let mut foreign = false;
    let mut added = Vec::new();
    let out = patch_json_keys(file, NEW_FILE_MODE, &[PROJECTS], busy, |obj| {
        added.clear();
        let projects = obj
            .entry(PROJECTS)
            .or_insert_with(|| Value::Object(Map::new()));
        let Some(projects) = projects.as_object_mut() else {
            foreign = true;
            return false;
        };
        for repo in &repos {
            let key = repo.to_string_lossy().into_owned();
            let entry = projects
                .entry(key)
                .or_insert_with(|| Value::Object(Map::new()));
            let Some(entry) = entry.as_object_mut() else {
                foreign = true;
                continue;
            };
            if entry.get(ACCEPTED).and_then(Value::as_bool) != Some(true) {
                entry.insert(ACCEPTED.into(), Value::Bool(true));
                added.push((*repo).clone());
            }
        }
        !foreign && !added.is_empty()
    })?;
    if foreign {
        bail!(
            "{}: `projects` or an entry of it is not an object; not changed",
            file.display()
        );
    }
    match out {
        WriteOutcome::GaveUp => bail!(
            "{} kept changing (is Claude Code writing it?); try again",
            file.display()
        ),
        WriteOutcome::Unchanged => Ok(Vec::new()),
        WriteOutcome::Written => Ok(added),
    }
}

/// The `--repo` repos of the agent's config that exist, as Claude Code keys them (the main
/// checkout's git root, resolved): with config sync on, the agent trusts these itself.
pub fn configured_repos(cfg: &AgentConfig) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in cfg.repos.values() {
        let p = super::config::expand_home(p);
        if p.is_dir() {
            let m = super::sync::main_root(&p, None);
            if !out.contains(&m) {
                out.push(m);
            }
        }
    }
    out
}

/// The record of the trusts the agent granted itself in a profile (paths), so they are never
/// taken for (and synced as) the owner's own.
fn granted_file(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir.join(format!("trust-granted-{profile}.json"))
}

/// The folders the agent trusted itself in `profile` (see [`grant`]).
pub fn granted(state_dir: &Path, profile: &str) -> BTreeSet<String> {
    std::fs::read(granted_file(state_dir, profile))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Whether the record of the agent's grants exists for `profile`.
pub fn granted_known(state_dir: &Path, profile: &str) -> bool {
    granted_file(state_dir, profile).exists()
}

/// Start the record of the agent's grants, when there is none, with every one of `repos`
/// trusted now: with no record (a new, wiped or re-joined fleet dir) nobody can tell the
/// agent's own earlier grants from the owner's, so none of them counts as the owner's. Trusts
/// given after this do; `pooltime agent trust` claims one back as the owner's ([`disown`]).
pub fn seed_granted(
    file: &Path,
    state_dir: &Path,
    profile: &str,
    repos: &[PathBuf],
) -> anyhow::Result<()> {
    let _one = record_lock();
    if granted_known(state_dir, profile) {
        return Ok(());
    }
    let record: BTreeSet<String> = trusted_among(file, repos)
        .iter()
        .map(|r| r.to_string_lossy().into_owned())
        .collect();
    write_granted(state_dir, profile, &record)
}

/// Take `repos` out of the record of the agent's grants: the owner trusted them
/// (`pooltime agent trust`), so config sync passes their trust on.
pub fn disown(state_dir: &Path, profile: &str, repos: &[PathBuf]) -> anyhow::Result<()> {
    let _one = record_lock();
    let mut record = granted(state_dir, profile);
    let before = record.len();
    for r in repos {
        record.remove(r.to_string_lossy().as_ref());
    }
    if record.len() != before {
        write_granted(state_dir, profile, &record)?;
    }
    Ok(())
}

/// The record is read and written as one: grants run on threads of their own.
fn record_lock() -> std::sync::MutexGuard<'static, ()> {
    static RECORD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    RECORD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write_granted(state_dir: &Path, profile: &str, record: &BTreeSet<String>) -> anyhow::Result<()> {
    crate::fsutil::create_private_dir(state_dir)?;
    crate::fsutil::atomic_write(
        &granted_file(state_dir, profile),
        &serde_json::to_vec(record)?,
        0o600,
    )?;
    Ok(())
}

/// Trust `repos` in the `.claude.json` at `file` on the agent's own account: those not trusted
/// yet are added to the record of its grants first (so a failed write still never reads as the
/// owner's trust), then trusted in one write. Returns the folders newly trusted. A folder already
/// trusted (by the owner) is left as theirs.
pub fn grant(
    file: &Path,
    state_dir: &Path,
    profile: &str,
    repos: &[PathBuf],
    busy: Busy,
) -> anyhow::Result<Vec<PathBuf>> {
    let already = trusted_among(file, repos);
    let new: Vec<PathBuf> = repos
        .iter()
        .filter(|r| r.is_absolute() && !already.contains(r))
        .cloned()
        .collect();
    if new.is_empty() {
        return Ok(Vec::new());
    }
    {
        let _one = record_lock();
        let mut record = granted(state_dir, profile);
        let before = record.len();
        record.extend(new.iter().map(|r| r.to_string_lossy().into_owned()));
        if record.len() != before {
            write_granted(state_dir, profile, &record)?;
        }
    }
    trust_all(file, &new, busy)
}

/// [`grant`] one folder for a session that starts there now: nobody tries again, and Claude Code
/// would refuse the folder. It may have to wait, so on a blocking thread.
pub async fn grant_for_start(
    file: PathBuf,
    state_dir: &Path,
    profile: &str,
    folder: PathBuf,
) -> anyhow::Result<()> {
    let (state_dir, profile) = (state_dir.to_path_buf(), profile.to_owned());
    tokio::task::spawn_blocking(move || grant(&file, &state_dir, &profile, &[folder], Busy::WRITE))
        .await
        .context("trusting a folder panicked")?
        .map(drop)
}

/// Which of `repos` the owner trusted (accepted Claude Code's trust prompt, or ran
/// `pooltime agent trust`): trusted, and not by the agent on its own account.
pub fn human_trusted(
    file: &Path,
    state_dir: &Path,
    profile: &str,
    repos: &[PathBuf],
) -> Vec<PathBuf> {
    let ours = granted(state_dir, profile);
    trusted_among(file, repos)
        .into_iter()
        .filter(|r| !ours.contains(r.to_string_lossy().as_ref()))
        .collect()
}

/// Which of `repos` are trusted in the `.claude.json` at `file`, from one read.
pub fn trusted_among(file: &Path, repos: &[PathBuf]) -> Vec<PathBuf> {
    let Some(projects) = crate::claude_code::read_top_key(file, PROJECTS) else {
        return Vec::new();
    };
    let accepted = |k: &str| {
        projects
            .get(k)
            .and_then(|e| e.get(ACCEPTED))
            .and_then(Value::as_bool)
            == Some(true)
    };
    repos
        .iter()
        .filter(|r| {
            // The key as given, else another spelling of the same folder (a symlinked path).
            accepted(r.to_string_lossy().as_ref())
                || projects.as_object().into_iter().flatten().any(|(k, _)| {
                    Path::new(k).file_name() == r.file_name()
                        && std::fs::canonicalize(k).is_ok_and(|c| c == **r)
                        && accepted(k)
                })
        })
        .cloned()
        .collect()
}

/// A repo named on the command line: a name from the agent's repos (`agent.toml` `repos` and
/// the repo roots' folders), else a folder path. Returns its name and absolute path.
pub fn resolve_repo(cfg: &AgentConfig, arg: &str) -> anyhow::Result<(String, PathBuf)> {
    if let Some(path) = cfg.all_repos().get(arg) {
        return Ok((arg.to_owned(), super::config::expand_home(path)));
    }
    let path = super::config::expand_home(arg);
    if !path.is_dir() {
        bail!("{arg} is neither a repo of this agent nor a folder");
    }
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    Ok((arg.to_owned(), path))
}

/// Trust each of `repos` (name, absolute path) in every profile the agent serves (`env_dir`:
/// the environment's `CLAUDE_CONFIG_DIR`). One line per repo and profile.
pub fn trust_repos(
    cfg: &AgentConfig,
    repos: &[(String, PathBuf)],
    home: &Path,
    env_dir: Option<PathBuf>,
) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    for dir in cfg.profile_dirs(env_dir) {
        let file = claude_json(&dir, home);
        for (name, path) in repos {
            let verb = if trust(&file, path)? {
                "trusted"
            } else {
                "already trusted"
            };
            lines.push(format!("{verb} {name} in {}", shown(&dir, home)));
        }
    }
    Ok(lines)
}

/// `pooltime agent trust`: the owner's own trust of `repos`, so taken out of the record of the
/// agent's grants in every profile it serves (config sync then passes it on).
pub fn claim_repos(
    cfg: &AgentConfig,
    state_dir: &Path,
    repos: &[(String, PathBuf)],
    home: &Path,
    env_dir: Option<PathBuf>,
) -> anyhow::Result<()> {
    let mains: Vec<PathBuf> = repos
        .iter()
        .map(|(_, p)| super::sync::main_root(p, None))
        .collect();
    for dir in cfg.profile_dirs(env_dir) {
        disown(state_dir, &Profile::from_dir(&dir, home).id, &mains)?;
    }
    Ok(())
}

/// The names of `repos` not trusted in the agent's default profile.
pub fn untrusted(
    cfg: &AgentConfig,
    repos: &[(String, PathBuf)],
    home: &Path,
    env_dir: Option<PathBuf>,
) -> Vec<String> {
    let Some(dir) = cfg.profile_dirs(env_dir).into_iter().next() else {
        return Vec::new();
    };
    let file = claude_json(&dir, home);
    repos
        .iter()
        .filter(|(_, p)| !is_trusted(&file, p))
        .map(|(n, _)| n.clone())
        .collect()
}

/// `dir` as written for a person: `~/…` under `home`.
pub fn shown(dir: &Path, home: &Path) -> String {
    match dir.strip_prefix(home) {
        Ok(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => dir.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_named_profiles_keep_their_state_in_different_files() {
        let home = Path::new("/h");
        assert_eq!(
            claude_json(&home.join(".claude"), home),
            home.join(".claude.json")
        );
        assert_eq!(
            claude_json(&home.join(".claude-personal"), home),
            home.join(".claude-personal/.claude.json")
        );
    }

    #[test]
    fn trusting_creates_the_file_privately_and_is_idempotent() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(".claude.json");
        let repo = Path::new("/Users/me/git/app");
        assert!(!is_trusted(&file, repo));
        assert!(trust(&file, repo).unwrap());
        assert!(is_trusted(&file, repo));
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let before = std::fs::read(&file).unwrap();
        assert!(!trust(&file, repo).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert!(!is_trusted(&file, Path::new("/Users/me/git/other")));
    }

    #[test]
    fn trusting_keeps_every_other_key() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(".claude.json");
        std::fs::write(
            &file,
            r#"{"numStartups": 3, "projects": {"/Users/me/git/app": {"allowedTools": ["x"], "hasTrustDialogAccepted": false}, "/other": {"a": 1}}, "zzz": {"k": "v"}}"#,
        )
        .unwrap();
        assert!(trust(&file, Path::new("/Users/me/git/app")).unwrap());
        let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["numStartups"], 3);
        assert_eq!(v["zzz"]["k"], "v");
        assert_eq!(v["projects"]["/other"]["a"], 1);
        let app = &v["projects"]["/Users/me/git/app"];
        assert_eq!(app["allowedTools"][0], "x");
        assert_eq!(app[ACCEPTED], true);
    }

    #[test]
    fn repos_are_trusted_in_every_served_profile() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        let a = home.join(".claude-a").to_string_lossy().into_owned();
        let b = home.join(".claude-b").to_string_lossy().into_owned();
        cfg.claude_profiles = vec![a.clone(), b.clone()];
        let repos = vec![("app".to_string(), PathBuf::from("/Users/me/git/app"))];
        assert_eq!(untrusted(&cfg, &repos, home, None), ["app"]);
        let lines = trust_repos(&cfg, &repos, home, None).unwrap();
        assert_eq!(
            lines,
            ["trusted app in ~/.claude-a", "trusted app in ~/.claude-b"]
        );
        assert!(untrusted(&cfg, &repos, home, None).is_empty());
        assert!(is_trusted(
            &home.join(".claude-b/.claude.json"),
            Path::new("/Users/me/git/app")
        ));
        let again = trust_repos(&cfg, &repos, home, None).unwrap();
        assert_eq!(again[0], "already trusted app in ~/.claude-a");
    }

    #[test]
    fn the_agents_own_grants_are_recorded_and_never_read_as_the_owners() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let file = root.join(".claude-personal/.claude.json");
        let state = root.join("fleet");
        let (a, b, c) = (root.join("git/a"), root.join("git/b"), root.join("git/c"));
        for r in [&a, &b, &c] {
            std::fs::create_dir_all(r).unwrap();
        }
        // The owner trusted `a` interactively.
        trust(&file, &a).unwrap();
        let mut cfg = AgentConfig::new("s".into(), "t".into(), "m".into(), "/c".into());
        cfg.repos
            .insert("b".into(), b.to_string_lossy().into_owned());
        cfg.repos.insert(
            "gone".into(),
            root.join("git/gone").to_string_lossy().into_owned(),
        );
        cfg.repo_roots = vec![root.join("git").to_string_lossy().into_owned()];
        // Only the configured repos, never every folder in a root.
        assert_eq!(configured_repos(&cfg), vec![b.clone()]);
        let all = [a.clone(), b.clone(), c.clone()];
        assert_eq!(
            grant(&file, &state, "p", &[a.clone(), b.clone()], Busy::WRITE).unwrap(),
            vec![b.clone()]
        );
        assert_eq!(trusted_among(&file, &all), [a.clone(), b.clone()]);
        // `a` stays the owner's; `b` is the agent's own.
        assert_eq!(human_trusted(&file, &state, "p", &all), vec![a.clone()]);
        assert!(
            grant(&file, &state, "p", std::slice::from_ref(&b), Busy::WRITE)
                .unwrap()
                .is_empty()
        );
        let mode = std::fs::metadata(state.join("trust-granted-p.json")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);
        // One write for many.
        let before = std::fs::read(&file).unwrap();
        assert!(trust_all(&file, &[a.clone(), b.clone()], Busy::WRITE)
            .unwrap()
            .is_empty());
        assert_eq!(std::fs::read(&file).unwrap(), before);
    }

    #[test]
    fn a_file_that_is_not_an_object_is_refused_and_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let repo = Path::new("/r");
        for text in [
            "[1, 2]",
            "{not json",
            r#"{"projects": 5}"#,
            r#"{"projects": {"/r": 1}}"#,
        ] {
            let file = d.path().join(".claude.json");
            std::fs::write(&file, text).unwrap();
            assert!(trust(&file, repo).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
        assert!(trust(&d.path().join("x.json"), Path::new("relative")).is_err());
    }
}
