//! The yes to entering a worktree of the session's own project (`[prompts] own_worktrees`).
//!
//! Claude Code asks before a session or its subagent enters a worktree that it "can't confirm as
//! its own", such as one nested in another worktree, and tells the pooltime plugin's
//! `PermissionRequest` hook. [`answer`] is what the hook prints: a yes, only when the call names a
//! folder that lies in `.claude/worktrees/` of the repository the session works in and was started
//! in, and git lists it as a worktree of that same repository. Anything else, and any doubt, is
//! `None`: nothing is printed, and the prompt stays as it is.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::config::AgentConfig;
use super::worktrees::parse_porcelain;
use crate::fleet::dialog::EVENT;

/// The tool whose prompt this answers.
pub const TOOL: &str = "EnterWorktree";
/// Where Claude Code keeps a project's worktrees, below its main checkout.
const FOLDER: &str = ".claude/worktrees";
/// All that git may take, over every question it is asked.
const GIT_LIMIT: Duration = Duration::from_secs(5);

/// What the hook prints for Claude Code's input `hook`, on a machine whose agent has its settings in
/// `fleet_dir`. `project` is where the session was started (`CLAUDE_PROJECT_DIR`).
pub fn answer(hook: &Value, fleet_dir: &Path, project: Option<OsString>) -> Option<String> {
    let git = Git {
        program: "git".into(),
        until: Instant::now() + GIT_LIMIT,
    };
    answer_with(hook, fleet_dir, Path::new(&project?), &git)
}

fn answer_with(hook: &Value, fleet_dir: &Path, project: &Path, git: &Git) -> Option<String> {
    let on = AgentConfig::load(fleet_dir).ok()?.prompts.own_worktrees;
    if !on || !own(hook, project, git)? {
        return None;
    }
    let yes = json!({"hookSpecificOutput": {
        "hookEventName": EVENT,
        "decision": {"behavior": "allow"},
    }});
    Some(yes.to_string())
}

/// Whether the prompt is for entering a worktree of the session's own repository. `None` where that
/// can't be told.
fn own(hook: &Value, project: &Path, git: &Git) -> Option<bool> {
    let text = |k: &str| hook.get(k).and_then(Value::as_str);
    if text("hook_event_name")? != EVENT || text("tool_name")? != TOOL {
        return Some(false);
    }
    // There Claude Code refuses what would ask, and a yes would undo that.
    if text("permission_mode")? == "dontAsk" {
        return Some(false);
    }
    let input = hook.get("tool_input")?.as_object()?;
    let target = named(input.get("path")?.as_str()?)?;
    // Anything beside the path is something this doesn't know.
    if input.len() != 1 {
        return Some(false);
    }

    let cwd = Path::new(text("cwd")?);
    let listed = parse_porcelain(&git.ask(cwd, &["worktree", "list", "--porcelain"])?);
    let (main, linked) = listed.split_first()?;
    if main.bare {
        return Some(false);
    }
    // Joined after the links are resolved: a link on the way from here is no such folder.
    let folder = main.path.canonicalize().ok()?.join(FOLDER);
    if target == folder || !target.starts_with(&folder) {
        return Some(false);
    }
    let is_target = |p: &Path| p.canonicalize().is_ok_and(|p| p == target);
    if !(linked.iter()).any(|e| !e.bare && !e.prunable && is_target(&e.path)) {
        return Some(false);
    }
    // Git lists what was there once: the folder may hold another repository by now.
    let (top, its) = git.whose(&target)?;
    let (_, here) = git.whose(cwd)?;
    let (_, started) = git.whose(project)?;
    Some(top == target && its == here && its == started)
}

/// The folder the call names, with its links resolved. `None` for a path that Claude Code may read
/// in another way than the file system does: a relative one, one with `..` (which may follow a
/// link), and one with something unseen in it or around it.
fn named(path: &str) -> Option<PathBuf> {
    let p = Path::new(path);
    let odd = path.trim() != path
        || path.chars().any(char::is_control)
        || !p.is_absolute()
        || p.components().any(|c| c == Component::ParentDir);
    if odd {
        return None;
    }
    p.canonicalize().ok().filter(|p| p.is_dir())
}

/// Git, which gets until then for everything.
struct Git {
    program: OsString,
    until: Instant,
}

impl Git {
    /// The top folder of the checkout `dir` is in and the git folder its repository's worktrees
    /// share, links resolved.
    fn whose(&self, dir: &Path) -> Option<(PathBuf, PathBuf)> {
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ];
        let said = self.ask(dir, &args)?;
        let mut lines = said.lines().map(|l| Path::new(l).canonicalize().ok());
        let both = (lines.next()??, lines.next()??);
        lines.next().is_none().then_some(both)
    }

    /// What git says in `dir`. `None` when it fails, or is not done in time: it is stopped then.
    fn ask(&self, dir: &Path, args: &[&str]) -> Option<String> {
        if !dir.is_absolute() {
            return None;
        }
        let mut c = Command::new(&self.program);
        c.arg("-C").arg(dir).args(args);
        // A session's own `GIT_DIR`, say, would have it look elsewhere.
        for (k, _) in std::env::vars_os().filter(|(k, _)| about_git(k)) {
            c.env_remove(k);
        }
        let mut child = (c.stdin(Stdio::null()))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        let (say, said) = mpsc::channel();
        // Read beside the wait: something git started may hold the pipe open longer than git runs.
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let read = out.read_to_end(&mut all).is_ok();
            let _ = say.send(read.then_some(all));
        });
        let left = || self.until.saturating_duration_since(Instant::now());
        let all = said.recv_timeout(left()).ok().flatten();
        let ended = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.success(),
                Ok(None) if all.is_some() && !left().is_zero() => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break false;
                }
            }
        };
        String::from_utf8(all.filter(|_| ended)?).ok()
    }
}

fn about_git(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with("GIT_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    /// A project with worktrees, a session in one of them, and an agent's settings.
    struct Rig {
        root: tempfile::TempDir,
        repo: PathBuf,
    }

    fn git(dir: &Path, args: &[&str]) {
        let mut c = Command::new("git");
        for (k, _) in std::env::vars_os().filter(|(k, _)| about_git(k)) {
            c.env_remove(k);
        }
        c.arg("-C").arg(dir);
        c.args(["-c", "user.name=T", "-c", "user.email=user@example.com"]);
        let out = c.args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    fn repo(at: &Path) {
        std::fs::create_dir_all(at).unwrap();
        git(at, &["init", "-q"]);
        git(at, &["commit", "-q", "--allow-empty", "-m", "one"]);
    }

    fn add(repo: &Path, at: &Path) -> PathBuf {
        git(
            repo,
            &["worktree", "add", "-q", "--detach", at.to_str().unwrap()],
        );
        at.to_owned()
    }

    impl Rig {
        fn new(own_worktrees: bool) -> Rig {
            let root = tempfile::tempdir().unwrap();
            let r = root.path().canonicalize().unwrap().join("shop");
            repo(&r);
            let rig = Rig { root, repo: r };
            rig.tree("here");
            let mut cfg = AgentConfig::new(
                "https://fleet.example".into(),
                "t".into(),
                "mini".into(),
                "cert.pem".into(),
            );
            cfg.prompts.own_worktrees = own_worktrees;
            cfg.save(&rig.fleet()).unwrap();
            rig
        }

        fn at(&self, name: &str) -> PathBuf {
            self.repo.join(FOLDER).join(name)
        }

        fn tree(&self, name: &str) -> PathBuf {
            add(&self.repo, &self.at(name))
        }

        fn fleet(&self) -> PathBuf {
            let d = self.root.path().join("fleet");
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// A script in git's place.
        fn fake_git(&self, script: &str) -> PathBuf {
            let at = self.root.path().join("fake-git");
            std::fs::write(&at, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
            at
        }

        /// Claude Code's input for a subagent of the session in `here`.
        fn asks(&self, path: &Path) -> Value {
            json!({"session_id": "s", "transcript_path": "/t.jsonl", "cwd": self.at("here"),
                "permission_mode": "auto", "agent_id": "a1", "agent_type": "general-purpose",
                "hook_event_name": "PermissionRequest", "tool_name": "EnterWorktree",
                "tool_input": {"path": path}})
        }

        fn said(&self, hook: &Value) -> Option<String> {
            answer_with(hook, &self.fleet(), &self.repo, &real_git())
        }

        fn yes(&self, path: &Path) -> bool {
            self.said(&self.asks(path)).is_some()
        }
    }

    /// With a limit that a busy machine doesn't reach.
    fn real_git() -> Git {
        Git {
            program: "git".into(),
            until: Instant::now() + Duration::from_secs(60),
        }
    }

    #[test]
    fn a_worktree_of_the_same_project_is_entered_with_a_plain_yes() {
        let rig = Rig::new(true);
        let other = rig.tree("other");
        let nested = add(&rig.repo, &other.join(FOLDER).join("nested"));
        let said: Value = serde_json::from_str(&rig.said(&rig.asks(&nested)).unwrap()).unwrap();
        // For this once: no rule, no other mode, no other input.
        let yes = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest",
            "decision": {"behavior": "allow"}}});
        assert_eq!(said, yes);
        assert!(rig.yes(&other), "beside the session's own");
        symlink(&other, rig.at("link")).unwrap();
        assert!(rig.yes(&rig.at("link")), "a link that stays inside");
        // A session at the main checkout, or in a folder of its worktree.
        let sub = rig.at("here").join("src");
        std::fs::create_dir(&sub).unwrap();
        for cwd in [&rig.repo, &sub] {
            let mut hook = rig.asks(&nested);
            hook["cwd"] = json!(cwd);
            assert!(rig.said(&hook).is_some(), "{cwd:?}");
        }
    }

    #[test]
    fn any_other_folder_leaves_the_prompt() {
        let rig = Rig::new(true);
        let other = rig.tree("other");
        assert!(rig.yes(&other));

        let outside = add(&rig.repo, &rig.root.path().join("outside"));
        assert!(!rig.yes(&outside), "a worktree somewhere else");
        let beside = add(&rig.repo, &rig.repo.join(".claude/worktrees-2/x"));
        assert!(!rig.yes(&beside), "a folder with a longer name");
        assert!(!rig.yes(&rig.repo), "the main checkout");
        assert!(!rig.yes(&rig.repo.join(FOLDER)), "the folder itself");

        symlink(&outside, rig.at("out")).unwrap();
        assert!(!rig.yes(&rig.at("out")), "a link out of it");
        assert!(!rig.yes(&rig.at("none")), "no such folder");
        std::fs::write(rig.at("file"), "").unwrap();
        assert!(!rig.yes(&rig.at("file")), "a file");
        let sub = other.join("src");
        std::fs::create_dir(&sub).unwrap();
        assert!(!rig.yes(&sub), "a folder in a worktree");
        std::fs::create_dir(rig.at("plain")).unwrap();
        assert!(!rig.yes(&rig.at("plain")), "one git doesn't list");
        repo(&rig.at("clone"));
        assert!(!rig.yes(&rig.at("clone")), "a repository of its own");
    }

    #[test]
    fn a_path_that_can_be_read_in_two_ways_leaves_the_prompt() {
        let rig = Rig::new(true);
        let other = rig.tree("other");
        let there = other.to_str().unwrap();
        for path in [
            format!("{there}/../other"),
            format!("{}/../other", rig.at("here").display()),
            ".claude/worktrees/other".into(),
            "other".into(),
            "~/other".into(),
            format!("{there} "),
            format!(" {there}"),
            format!("{there}\n"),
            format!("{there}\0"),
            String::new(),
        ] {
            assert!(!rig.yes(Path::new(&path)), "{path:?}");
        }
    }

    #[test]
    fn another_repositorys_worktree_leaves_the_prompt() {
        let rig = Rig::new(true);
        let shop2 = rig.repo.with_file_name("shop2");
        repo(&shop2);
        let its = add(&shop2, &shop2.join(FOLDER).join("x"));
        assert!(!rig.yes(&its));
        let within = add(&shop2, &rig.at("theirs"));
        assert!(!rig.yes(&within), "in this project's folder");

        // Git still lists the one that was there.
        let was = rig.tree("was");
        std::fs::remove_dir_all(&was).unwrap();
        repo(&was);
        assert!(!rig.yes(&was), "another repository in a worktree's place");
        let gone = rig.tree("gone");
        std::fs::remove_file(gone.join(".git")).unwrap();
        assert!(!rig.yes(&gone), "one that lost its .git");

        // The session was started in one project and went to another.
        let mut hook = rig.asks(&its);
        hook["cwd"] = json!(shop2);
        assert!(rig.said(&hook).is_none(), "the project it went to");
        let plain = rig.root.path();
        let there = answer_with(&hook, &rig.fleet(), plain, &real_git());
        assert!(there.is_none(), "started in no project");
        let there = answer_with(&hook, &rig.fleet(), &shop2, &real_git());
        assert!(there.is_some(), "the one it was started in");
    }

    #[test]
    fn a_link_in_place_of_the_folder_leaves_the_prompt() {
        let rig = Rig::new(true);
        rig.tree("other");
        let moved = rig.root.path().join("moved");
        std::fs::rename(rig.repo.join(".claude"), &moved).unwrap();
        symlink(&moved, rig.repo.join(".claude")).unwrap();
        git(&rig.repo, &["worktree", "repair"]);
        assert!(!rig.yes(&rig.at("other")));
    }

    #[test]
    fn a_call_that_is_not_just_that_leaves_the_prompt() {
        let rig = Rig::new(true);
        let hook = rig.asks(&rig.tree("other"));
        assert!(rig.said(&hook).is_some());
        let path = hook["tool_input"]["path"].clone();
        for (at, v) in [
            // Makes a new worktree.
            ("/tool_input", json!({})),
            ("/tool_input", json!({"name": "new"})),
            ("/tool_input", json!({"path": path, "name": "new"})),
            ("/tool_input", json!({"path": path, "later": true})),
            ("/tool_input", json!([path])),
            ("/tool_input", path.clone()),
            ("/tool_input/path", json!([path])),
            ("/tool_input/path", Value::Null),
            ("/tool_name", json!("ExitWorktree")),
            ("/tool_name", json!("Bash")),
            ("/hook_event_name", json!("PreToolUse")),
            ("/permission_mode", json!("dontAsk")),
            ("/permission_mode", Value::Null),
            ("/cwd", json!(rig.root.path())),
            ("/cwd", json!("shop")),
            ("/cwd", Value::Null),
        ] {
            let mut other = hook.clone();
            *other.pointer_mut(at).unwrap() = v.clone();
            assert_eq!(rig.said(&other), None, "{at} {v}");
        }
        for v in [Value::Null, json!([]), json!({}), json!("x")] {
            assert_eq!(rig.said(&v), None, "{v}");
        }
    }

    #[test]
    fn it_is_off_until_it_is_turned_on() {
        let rig = Rig::new(false);
        let hook = rig.asks(&rig.tree("other"));
        assert_eq!(rig.said(&hook), None);
        let toml = AgentConfig::path(&rig.fleet());
        let off = std::fs::read_to_string(&toml).unwrap();
        assert!(!off.contains("prompts"), "nothing is written for it: {off}");
        let on = format!("{off}\n[prompts]\nown_worktrees = true\n");
        std::fs::write(&toml, &on).unwrap();
        assert!(rig.said(&hook).is_some(), "the next prompt");
        // Settings that can't be read, or no agent at all.
        std::fs::write(&toml, format!("{on}\noops")).unwrap();
        assert_eq!(rig.said(&hook), None);
        std::fs::remove_file(&toml).unwrap();
        assert_eq!(rig.said(&hook), None);
    }

    #[test]
    fn without_an_answer_from_git_the_prompt_stays() {
        let rig = Rig::new(true);
        let hook = rig.asks(&rig.tree("other"));
        let with = |program: PathBuf, limit: Duration| {
            let git = Git {
                program: program.into(),
                until: Instant::now() + limit,
            };
            answer_with(&hook, &rig.fleet(), &rig.repo, &git)
        };
        let long = Duration::from_secs(60);
        assert_eq!(with(rig.root.path().join("none"), long), None, "no git");
        // What it says counts only once it ended well.
        let fails = rig.fake_git("git \"$@\"; exit 1");
        assert_eq!(with(fails, long), None, "git fails");
        let fine = rig.fake_git("exec git \"$@\"");
        assert!(with(fine, long).is_some(), "the script is not why");
        // Ends when this test is done, had nothing stopped it.
        let slow = rig.fake_git("git \"$@\"; exec sleep 300");
        assert_eq!(with(slow, Duration::from_millis(300)), None, "too slow");
        // It is done, and something it started still holds its output.
        let held = rig.fake_git("sleep 5 & exec git \"$@\"");
        assert_eq!(with(held, Duration::from_millis(300)), None, "never whole");
    }
}
