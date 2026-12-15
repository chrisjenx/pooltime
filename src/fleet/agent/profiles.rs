//! The Claude Code profiles (settings dirs) one agent serves, each driven through its own
//! [`ClaudeCli`] with an explicit `CLAUDE_CONFIG_DIR`, so nothing one profile does reaches
//! another.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::bail;

use super::config::AgentConfig;
use crate::claude_code::Profile;
use crate::fleet::claude::ClaudeCli;

const CONFIG_DIR_VAR: &str = "CLAUDE_CONFIG_DIR";

/// One profile and the only way the agent runs Claude Code in it.
#[derive(Clone, Debug)]
pub struct ProfileCli {
    /// The settings dir's basename without leading dots; `default` for `~/.claude`.
    pub id: String,
    pub label: String,
    pub dir: PathBuf,
    /// The first configured profile: new sessions start here unless told otherwise, and it is
    /// the only one the agent writes to (sharing, plugin installs, join).
    pub default: bool,
    /// Runs with `CLAUDE_CONFIG_DIR` set to `dir`, whatever the agent's own environment says.
    pub cli: ClaudeCli,
}

/// Every profile this agent serves, the default first.
#[derive(Debug)]
pub struct ProfileSet {
    profiles: Vec<ProfileCli>,
}

impl ProfileSet {
    /// One [`ProfileCli`] per [`AgentConfig::profile_dirs`] (with no `claude_profiles`, the dir
    /// `base` resolves), each a copy of `base` pinned to its dir. A command that pins the dir
    /// in a way that can't be rewritten (a wrapper script) serves one profile only; two dirs
    /// with the same id are refused. `home` decides which dir is `default`.
    pub fn new(cfg: &AgentConfig, base: &ClaudeCli, home: &Path) -> anyhow::Result<ProfileSet> {
        let dirs = cfg.profile_dirs(Some(base.resolved_config_dir()));
        let argv = without_config_dir(&base.argv);
        if dirs.len() > 1 && is_wrapper(&argv) {
            bail!(
                "a wrapper claude command can serve one profile; list the claude binary itself \
                 to serve several"
            );
        }
        let mut seen = HashSet::new();
        let mut profiles = Vec::with_capacity(dirs.len());
        for (i, dir) in dirs.into_iter().enumerate() {
            let id = Profile::from_dir(&dir, home).id;
            if !seen.insert(id.clone()) {
                bail!(
                    "two configured profiles have the id {id} ({}): give each settings folder \
                     its own name",
                    dir.display()
                );
            }
            let mut cli = base.clone();
            cli.argv = argv.clone();
            cli.config_dir = Some(dir.clone());
            cli.env
                .insert(CONFIG_DIR_VAR.into(), dir.to_string_lossy().into_owned());
            cli.prs = Arc::default();
            profiles.push(ProfileCli {
                label: Self::label_for(&id, &cfg.profile_labels),
                id,
                dir,
                default: i == 0,
                cli,
            });
        }
        Ok(ProfileSet { profiles })
    }

    pub fn default(&self) -> &ProfileCli {
        &self.profiles[0]
    }

    pub fn get(&self, id: &str) -> Option<&ProfileCli> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn all(&self) -> &[ProfileCli] {
        &self.profiles
    }

    /// The configured name, else `Default` for `default`, else the id without a leading
    /// `claude-`, capitalised (`claude-work` → `Work`).
    pub fn label_for(id: &str, overrides: &BTreeMap<String, String>) -> String {
        if let Some(l) = overrides.get(id).filter(|l| !l.trim().is_empty()) {
            return l.trim().to_owned();
        }
        let base = id
            .strip_prefix("claude-")
            .filter(|b| !b.is_empty())
            .unwrap_or(id);
        let mut chars = base.chars();
        match chars.next() {
            Some(c) => c.to_uppercase().chain(chars).collect(),
            None => id.to_owned(),
        }
    }
}

/// `argv` without a leading `env`'s `CLAUDE_CONFIG_DIR=` assignment (each profile sets its
/// own), and without the `env` when nothing else is left for it to set.
fn without_config_dir(argv: &[String]) -> Vec<String> {
    let Some((first, rest)) = argv.split_first() else {
        return Vec::new();
    };
    if basename(first) != "env" {
        return argv.to_vec();
    }
    let assigns = rest.iter().take_while(|w| is_assignment(w)).count();
    let kept: Vec<String> = rest[..assigns]
        .iter()
        .filter(|w| !w.starts_with(&format!("{CONFIG_DIR_VAR}=")))
        .cloned()
        .collect();
    let mut out = Vec::with_capacity(argv.len());
    if !kept.is_empty() || assigns == rest.len() {
        out.push(first.clone());
    }
    out.extend(kept);
    out.extend(rest[assigns..].iter().cloned());
    out
}

/// Whether the program `argv` runs (after an `env K=V …` prefix) is something other than
/// `claude` itself, which could pick its own config dir.
fn is_wrapper(argv: &[String]) -> bool {
    let mut words = argv.iter();
    let Some(mut program) = words.next() else {
        return false;
    };
    if basename(program) == "env" {
        match words.find(|w| !is_assignment(w)) {
            Some(p) => program = p,
            None => return true,
        }
    }
    basename(program) != "claude"
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Fake profiles in a temp dir and a fake `claude` that logs the `CLAUDE_CONFIG_DIR` it was
/// given; nothing here reads or writes a real profile.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use super::{AgentConfig, ClaudeCli, ProfileSet};

    /// Logs `dir|cwd|args` per run; `agents` lists `<dir>/agents.json`; `--bg` starts the job
    /// named in `<dir>/bg-job` for the session in `<dir>/bg-session`, writing its state.json.
    const SCRIPT: &str = r#"#!/bin/sh
printf '%s|%s|%s\n' "${CLAUDE_CONFIG_DIR-<unset>}" "$PWD" "$*" >> "$FAKE_LOG"
case "$1" in
  --version) echo "2.1.99 (Claude Code)" ;;
  agents) cat "$CLAUDE_CONFIG_DIR/agents.json" 2>/dev/null || echo '[]' ;;
  --bg)
    job=$(cat "$CLAUDE_CONFIG_DIR/bg-job")
    mkdir -p "$CLAUDE_CONFIG_DIR/jobs/$job"
    printf '{"sessionId":"%s","name":"new","state":"working","cwd":"%s"}' "$(cat "$CLAUDE_CONFIG_DIR/bg-session")" "$PWD" > "$CLAUDE_CONFIG_DIR/jobs/$job/state.json"
    printf 'backgrounded · %s · placed\n  claude agents ...\n' "$job" ;;
  *) true ;;
esac
"#;

    #[derive(Debug, Clone, PartialEq)]
    pub(crate) struct Call {
        pub dir: String,
        pub cwd: String,
        pub args: String,
    }

    pub(crate) struct FakeProfiles {
        pub tmp: tempfile::TempDir,
        names: Vec<String>,
    }

    impl FakeProfiles {
        /// Profile dirs `names` (e.g. `.claude-a`) under a temp home, each listing no sessions.
        pub fn new(names: &[&str]) -> FakeProfiles {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().unwrap();
            let f = FakeProfiles {
                tmp,
                names: names.iter().map(|n| (*n).to_owned()).collect(),
            };
            for i in 0..names.len() {
                std::fs::create_dir_all(f.dir(i)).unwrap();
                std::fs::write(f.dir(i).join("agents.json"), "[]").unwrap();
            }
            std::fs::create_dir_all(f.root().join("bin")).unwrap();
            std::fs::create_dir_all(f.root().join("fleet")).unwrap();
            let bin = f.root().join("bin/claude");
            std::fs::write(&bin, SCRIPT).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            f
        }

        pub fn root(&self) -> PathBuf {
            self.tmp.path().canonicalize().unwrap()
        }

        pub fn home(&self) -> PathBuf {
            self.root().join("home")
        }

        pub fn dir(&self, i: usize) -> PathBuf {
            self.home().join(&self.names[i])
        }

        pub fn argv(&self) -> Vec<String> {
            vec![self
                .root()
                .join("bin/claude")
                .to_string_lossy()
                .into_owned()]
        }

        pub fn base(&self) -> ClaudeCli {
            let mut cli = ClaudeCli::new(self.argv());
            cli.env.insert(
                "FAKE_LOG".into(),
                self.root().join("calls.log").to_string_lossy().into_owned(),
            );
            cli
        }

        pub fn cfg(&self) -> AgentConfig {
            let mut cfg = AgentConfig::new(
                "https://fleet.invalid".into(),
                "t".into(),
                "m".into(),
                self.root().join("fleet/agent-server.pem"),
            );
            cfg.claude = self.argv();
            cfg.claude_profiles = (0..self.names.len())
                .map(|i| self.dir(i).to_string_lossy().into_owned())
                .collect();
            cfg
        }

        pub fn set(&self) -> ProfileSet {
            ProfileSet::new(&self.cfg(), &self.base(), &self.home()).unwrap()
        }

        pub fn calls(&self) -> Vec<Call> {
            std::fs::read_to_string(self.root().join("calls.log"))
                .unwrap_or_default()
                .lines()
                .map(|l| {
                    let mut p = l.splitn(3, '|');
                    let mut next = || p.next().unwrap_or("").to_owned();
                    Call {
                        dir: next(),
                        cwd: next(),
                        args: next(),
                    }
                })
                .collect()
        }

        /// Profile `i` lists these `(job id, session id, cwd)` sessions.
        #[allow(dead_code)]
        pub fn sessions(&self, i: usize, rows: &[(&str, &str, &str)]) {
            let rows: Vec<_> = rows
                .iter()
                .map(|(job, sid, cwd)| {
                    serde_json::json!({
                        "id": job, "sessionId": sid, "name": format!("s-{job}"),
                        "cwd": cwd, "kind": "background", "state": "working",
                    })
                })
                .collect();
            std::fs::write(
                self.dir(i).join("agents.json"),
                serde_json::to_string(&rows).unwrap(),
            )
            .unwrap();
        }

        /// Every file under profile `i`, for byte-for-byte comparisons.
        #[allow(dead_code)]
        pub fn snapshot(&self, i: usize) -> BTreeMap<PathBuf, Vec<u8>> {
            fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
                let Ok(rd) = std::fs::read_dir(dir) else {
                    return;
                };
                for e in rd.flatten() {
                    let p = e.path();
                    let meta = std::fs::symlink_metadata(&p).unwrap();
                    if meta.is_dir() {
                        out.insert(p.clone(), Vec::new());
                        walk(&p, out);
                    } else if meta.file_type().is_symlink() {
                        let to = std::fs::read_link(&p).unwrap();
                        out.insert(p, to.to_string_lossy().as_bytes().to_vec());
                    } else {
                        out.insert(p.clone(), std::fs::read(&p).unwrap());
                    }
                }
            }
            let mut out = BTreeMap::new();
            walk(&self.dir(i), &mut out);
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeProfiles;
    use super::*;

    #[tokio::test]
    async fn each_profile_cli_sets_its_own_config_dir() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let set = f.set();
        for p in set.all() {
            p.cli.run(&["--version"], None).await.unwrap();
        }
        let calls = f.calls();
        let dirs: Vec<&str> = calls.iter().map(|c| c.dir.as_str()).collect();
        assert_eq!(
            dirs,
            [f.dir(0).to_str().unwrap(), f.dir(1).to_str().unwrap()],
            "each run carries its own profile's dir, never the agent's"
        );
        assert_eq!(set.default().id, "claude-a");
        assert!(set.default().default && !set.all()[1].default);
        assert_eq!(set.get("claude-b").unwrap().dir, f.dir(1));
        assert!(set.get("claude-c").is_none());
    }

    #[test]
    fn env_prefix_config_dir_is_replaced() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let cfg = f.cfg();
        let bin = f.argv()[0].clone();
        let mut base = f.base();
        base.argv = vec![
            "env".into(),
            "CLAUDE_CONFIG_DIR=/elsewhere".into(),
            "FOO=1".into(),
            bin.clone(),
        ];
        let set = ProfileSet::new(&cfg, &base, &f.home()).unwrap();
        for (i, p) in set.all().iter().enumerate() {
            assert_eq!(p.cli.argv, ["env", "FOO=1", bin.as_str()]);
            let dir = f.dir(i).to_string_lossy().into_owned();
            assert_eq!(p.cli.env.get("CLAUDE_CONFIG_DIR"), Some(&dir));
            assert_eq!(p.cli.resolved_config_dir(), f.dir(i));
        }
        // Only the dir: `env` with nothing else left is dropped.
        base.argv = vec!["env".into(), "CLAUDE_CONFIG_DIR=/x".into(), bin.clone()];
        let set = ProfileSet::new(&cfg, &base, &f.home()).unwrap();
        assert_eq!(set.default().cli.argv, [bin.as_str()]);
    }

    #[test]
    fn wrapper_with_two_profiles_is_refused() {
        let f = FakeProfiles::new(&[".claude-a", ".claude-b"]);
        let cfg = f.cfg();
        let mut base = f.base();
        base.argv = vec!["/usr/local/bin/claude-work-wrapper".into()];
        let err = ProfileSet::new(&cfg, &base, &f.home())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("wrapper"), "{err}");
        base.argv = vec!["env".into(), "X=1".into(), "my-claude".into()];
        assert!(ProfileSet::new(&cfg, &base, &f.home()).is_err());
    }

    #[test]
    fn wrapper_with_one_profile_is_allowed() {
        let f = FakeProfiles::new(&[".claude-a"]);
        let mut base = f.base();
        base.argv = vec!["sh".into(), "/opt/claude-wrapper.sh".into()];
        let set = ProfileSet::new(&f.cfg(), &base, &f.home()).unwrap();
        assert_eq!(set.all().len(), 1);
        let p = set.default();
        // Still told its dir explicitly.
        assert_eq!(
            p.cli.env.get("CLAUDE_CONFIG_DIR").map(String::as_str),
            f.dir(0).to_str()
        );
    }

    #[test]
    fn duplicate_profile_ids_are_refused() {
        let f = FakeProfiles::new(&[".claude-a"]);
        let other = f.tmp.path().join("elsewhere/.claude-a");
        let mut cfg = f.cfg();
        cfg.claude_profiles
            .push(other.to_string_lossy().into_owned());
        let err = ProfileSet::new(&cfg, &f.base(), &f.home())
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("claude-a"), "{err}");
    }

    #[test]
    fn labels_derive_and_override() {
        let none = BTreeMap::new();
        assert_eq!(ProfileSet::label_for("claude-work", &none), "Work");
        assert_eq!(ProfileSet::label_for("claude-personal", &none), "Personal");
        assert_eq!(ProfileSet::label_for("default", &none), "Default");
        assert_eq!(ProfileSet::label_for("other", &none), "Other");
        let mut over = BTreeMap::new();
        over.insert("claude-work".to_string(), "Office".to_string());
        assert_eq!(ProfileSet::label_for("claude-work", &over), "Office");
        // The default profile's id from the home dir.
        let f = FakeProfiles::new(&[".claude"]);
        let set = f.set();
        assert_eq!(
            (set.default().id.as_str(), set.default().label.as_str()),
            ("default", "Default")
        );
    }
}
