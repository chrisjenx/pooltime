//! Claude Code's workspace trust for the agent's repos. A session refuses to start in a folder
//! nobody accepted the trust prompt for; the state is
//! `projects[<absolute path>].hasTrustDialogAccepted` in the profile's `.claude.json`
//! (`~/.claude.json` for `~/.claude`, `D/.claude.json` for any other settings dir `D`).

use std::path::{Path, PathBuf};

use anyhow::bail;
use serde_json::{Map, Value};

use super::config::AgentConfig;
use crate::claude_code::{patch_json_keys, Profile};
use crate::fsutil::WriteOutcome;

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
    let out = patch_json_keys(file, NEW_FILE_MODE, &[PROJECTS], |obj| {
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
