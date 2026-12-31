//! The yes to entering a worktree of the session's own project (`[prompts] own_worktrees`).
//!
//! Claude Code asks before a session or its subagent enters a worktree that it "can't confirm as
//! its own", such as one nested in another worktree, and tells the pooltime plugin's
//! `PermissionRequest` hook. [`answer`] is what the hook prints: a yes, only when the call names a
//! folder that lies in `.claude/worktrees/` of the repository the session works in and was started
//! in, and git lists it as a worktree of that same repository. Anything else, and any doubt, is
//! `None`: nothing is printed, and the prompt stays as it is.
//!
//! The session can write in the folder it works in, so nothing in there is taken for the truth: in a
//! worktree `.git` is a plain file, and one that names another repository makes git answer for that.
//! The repository named must know the folder too, which it says in its own git folder.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::config::AgentConfig;
use super::sync::normalize_remote;
use super::worktrees::parse_porcelain;
use crate::fleet::dialog::EVENT;
use crate::fleet::looks::unseen;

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
    if on.is_off() {
        return None;
    }
    let main = own(hook, project, git)?;
    if !on.covers(|| origin(&main, git)) {
        return None;
    }
    let yes = json!({"hookSpecificOutput": {
        "hookEventName": EVENT,
        "decision": {"behavior": "allow"},
    }});
    Some(yes.to_string())
}

/// The main checkout of the session's own repository, when the prompt is for entering a worktree of
/// that. `None` for anything else, and where that can't be told.
fn own(hook: &Value, project: &Path, git: &Git) -> Option<PathBuf> {
    let text = |k: &str| hook.get(k).and_then(Value::as_str);
    if text("hook_event_name")? != EVENT || text("tool_name")? != TOOL {
        return None;
    }
    // There Claude Code refuses what would ask, and a yes would undo that.
    if text("permission_mode")? == "dontAsk" {
        return None;
    }
    let input = hook.get("tool_input")?.as_object()?;
    let target = named(input.get("path")?.as_str()?)?;
    // Anything beside the path is something this doesn't know.
    if input.len() != 1 {
        return None;
    }

    let cwd = Path::new(text("cwd")?);
    let listed = parse_porcelain(&git.ask(cwd, &["worktree", "list", "--porcelain"])?);
    let (main, linked) = listed.split_first()?;
    if main.bare {
        return None;
    }
    let main = main.path.canonicalize().ok()?;
    // Its worktrees, by its own word: links resolved, and none that is gone.
    let there = linked.iter().filter(|e| !e.bare && !e.prunable);
    let linked: Vec<PathBuf> = there.filter_map(|e| e.path.canonicalize().ok()).collect();
    let folder = main.join(FOLDER);
    if target == folder || !target.starts_with(&folder) || !linked.contains(&target) {
        return None;
    }
    // Git lists what was there once: the folder may hold another repository by now.
    let (top, its) = git.whose(&target)?;
    if top != target {
        return None;
    }
    let stands_in = |at: &Path| {
        let (top, repository) = git.whose(at)?;
        (repository == its && is_in(&top, &main, &linked)).then_some(top)
    };
    stands_in(cwd)?;
    // Started at the top of it, not somewhere below: a project checked out inside this one is no part
    // of it, but git takes it for one once its own `.git` is moved away. The path as it was given, no
    // links followed: a session can put a link to any checkout in place of the folder it started in.
    if stands_in(project)? != project {
        return None;
    }
    Some(main)
}

/// Whether the checkout `top`, which git took for one of the repository's by the `.git` in it, really
/// is: the `main` one, or a worktree in `.claude/worktrees/` of that or of another such worktree.
///
/// - The repository lists it: a `.git` file can name any repository, which needn't know the folder.
/// - It lies where a worktree does: `git worktree repair` has the repository list any folder whose
///   `.git` names one of its worktrees, such as another project's checkout inside this one.
fn is_in(top: &Path, main: &Path, linked: &[PathBuf]) -> bool {
    let mut at = top;
    while at != main {
        let placed = at.parent().is_some_and(|p| p.ends_with(FOLDER));
        if !placed || !linked.iter().any(|l| l == at) {
            return false;
        }
        // The checkout that has this `.claude/worktrees/`.
        let Some(around) = at.ancestors().nth(3) else {
            return false;
        };
        at = around;
    }
    true
}

/// Whether there is a `.git` of any kind in `dir`, or that can't be told.
fn has_git(dir: &Path) -> bool {
    let git = std::fs::symlink_metadata(dir.join(".git"));
    !git.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// The project that the checkout `main` has as its `origin`, as `host/owner/repo` in lower case.
fn origin(main: &Path, git: &Git) -> Option<String> {
    // The repository's own word, of which there is one.
    let of = [
        "config",
        "--local",
        "--no-includes",
        "--get-all",
        "remote.origin.url",
    ];
    let said = git.ask(main, &of)?;
    let mut urls = said.lines();
    let url = urls.next()?;
    urls.next().is_none().then(|| normalize_remote(url))?
}

/// The folder the call names. `None` for a path that may mean another folder to Claude Code, or a
/// moment later: one that isn't spelled out from the root, with something unseen in it, or that goes
/// through a link, which could be pointed elsewhere by then.
fn named(path: &str) -> Option<PathBuf> {
    let p = Path::new(path);
    let odd = path.trim() != path
        || path.chars().any(|c| c.is_control() || unseen(c))
        || !p.is_absolute()
        || p.components().any(|c| c == Component::ParentDir);
    if odd {
        return None;
    }
    let real = p.canonicalize().ok()?;
    (real == p && real.is_dir()).then_some(real)
}

/// Git, which gets until then for everything.
struct Git {
    program: OsString,
    until: Instant,
}

impl Git {
    /// The top folder of the checkout `dir` is in and the git folder its repository's worktrees
    /// share, links resolved. `None` when the top is not the first folder from `dir` up that has a
    /// `.git`: that can have git name any other (`core.worktree`).
    fn whose(&self, dir: &Path) -> Option<(PathBuf, PathBuf)> {
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ];
        let said = self.ask(dir, &args)?;
        let mut lines = said.lines().map(|l| Path::new(l).canonicalize().ok());
        let (top, common) = (lines.next()??, lines.next()??);
        let dir = dir.canonicalize().ok()?;
        let first = dir.ancestors().find(|a| has_git(a))?;
        (lines.next().is_none() && first == top).then_some((top, common))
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
    use super::super::config::OwnWorktrees;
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
        // Never a repository around the temporary folder.
        c.env("GIT_CEILING_DIRECTORIES", dir.parent().unwrap());
        c.arg("-C").arg(dir);
        c.args(["-c", "user.name=T", "-c", "user.email=user@example.com"]);
        // A commit starts it in the background otherwise, and it removes the worktree that is just
        // being added as a broken one (#668).
        c.args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"]);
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
        fn new(own_worktrees: impl Into<OwnWorktrees>) -> Rig {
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
            cfg.prompts.own_worktrees = own_worktrees.into();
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
        // It could lead elsewhere by the time it is followed.
        symlink(&other, rig.at("in")).unwrap();
        assert!(!rig.yes(&rig.at("in")), "a link that stays inside");
        let shop = rig.root.path().canonicalize().unwrap().join("shop-link");
        symlink(&rig.repo, &shop).unwrap();
        assert!(!rig.yes(&shop.join(FOLDER).join("other")), "a link above");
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
        for unseen in ["o\u{200b}", "o\u{2066}", "\u{feff}o"] {
            assert!(!rig.yes(&rig.tree(unseen)), "{unseen:?}");
        }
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
            format!("{there}\u{200b}"),
            format!("{there}\u{202e}"),
            format!("{there}\u{feff}"),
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
        // Git keeps one that is locked, and says for the folder what holds around it.
        let locked = rig.tree("locked");
        git(&rig.repo, &["worktree", "lock", locked.to_str().unwrap()]);
        assert!(rig.yes(&locked));
        std::fs::remove_file(locked.join(".git")).unwrap();
        assert!(!rig.yes(&locked), "a locked one that lost its .git");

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

    /// Has `.git` in `at` name the worktree `foo` of `other`, and `other` list `at` in its place if
    /// `repaired`.
    fn pass_for(at: &Path, other: &Path, foo: &str, repaired: bool) {
        add(other, &other.join(FOLDER).join(foo));
        names(at, &other.join(".git/worktrees").join(foo));
        if repaired {
            git(at, &["worktree", "repair"]);
            let list = real_git().ask(other, &["worktree", "list", "--porcelain"]);
            let mut list = parse_porcelain(&list.unwrap()).into_iter();
            assert!(list.any(|e| e.path == at), "{at:?} is not listed");
        }
    }

    /// Has `.git` in `at` name the git folder `theirs`.
    fn names(at: &Path, theirs: &Path) {
        let file = at.join(".git");
        if file.is_dir() {
            std::fs::rename(&file, at.join("was.git")).unwrap();
        }
        std::fs::write(&file, format!("gitdir: {}\n", theirs.display())).unwrap();
    }

    /// `.git` in a worktree is a plain file, in the folder that the session writes to.
    #[test]
    fn a_git_file_that_names_another_repository_leaves_the_prompt() {
        let each = |around: bool, whole: bool, repaired: bool| {
            let what = format!("around: {around}, whole: {whole}, repaired: {repaired}");
            let rig = Rig::new(true);
            // Beside the session's project, or around it: then the session is in its folder.
            let other = match around {
                false => rig.repo.with_file_name("other"),
                true => rig.repo.parent().unwrap().to_owned(),
            };
            repo(&other);
            let its = add(&other, &other.join(FOLDER).join("its"));
            let here = rig.at("here");
            if whole {
                names(&here, &other.join(".git"));
            } else {
                pass_for(&here, &other, "foo", repaired);
            }

            let mut hook = rig.asks(&its);
            for project in [&here, &rig.repo, &other] {
                let said = answer_with(&hook, &rig.fleet(), project, &real_git());
                assert_eq!(said, None, "{what}: started in {project:?}");
            }
            // It went to the other one since.
            hook["cwd"] = json!(other);
            let said = answer_with(&hook, &rig.fleet(), &here, &real_git());
            assert_eq!(said, None, "{what}: only started there");
            let said = answer_with(&hook, &rig.fleet(), &other, &real_git());
            assert!(said.is_some(), "{what}: the other one's own session");
        };
        for around in [false, true] {
            each(around, true, false);
            each(around, false, false);
            each(around, false, true);
        }
    }

    /// Projects checked out inside the rig's, each in its own way.
    fn inside(rig: &Rig) -> Vec<PathBuf> {
        let lib = rig.repo.with_file_name("lib");
        repo(&lib);
        let own = [
            rig.repo.join("vendor/m"),
            // As deep as a worktree is.
            rig.repo.join("a/b/m"),
            rig.at("here").join("m"),
            rig.at("m"),
        ];
        own.iter().for_each(|at| repo(at));
        let url = lib.to_str().unwrap();
        let file = "protocol.file.allow=always";
        git(
            &rig.repo,
            &["-c", file, "submodule", "add", "-q", url, "sub/m"],
        );
        let mut all = own.to_vec();
        all.push(rig.repo.join("sub/m"));
        all.push(add(&lib, &rig.repo.join("x")));
        all
    }

    /// Git looks further up once a checkout has no `.git`, and finds the one around it.
    #[test]
    fn a_project_in_another_one_cant_pass_for_it_without_its_git() {
        let rig = Rig::new(true);
        let its = rig.tree("its");
        for m in inside(&rig) {
            let mut hook = rig.asks(&its);
            hook["cwd"] = json!(m);
            let started_there = || answer_with(&hook, &rig.fleet(), &m, &real_git());
            assert_eq!(started_there(), None, "{m:?} as it is");
            std::fs::rename(m.join(".git"), m.join("was.git")).unwrap();
            assert_eq!(started_there(), None, "{m:?} without its .git");
            // It is just a folder of the project now, to a session that was started in that.
            assert!(rig.said(&hook).is_some(), "{m:?}");
        }
    }

    /// Its `.git` names one of the other's worktrees, and git put it in that one's place.
    #[test]
    fn a_project_in_another_one_cant_pass_for_its_worktree() {
        let rig = Rig::new(true);
        let its = rig.tree("its");
        // One in `.claude/worktrees/` itself can't be told from a worktree then.
        let elsewhere = inside(&rig).into_iter().filter(|m| *m != rig.at("m"));
        for (n, m) in elsewhere.enumerate() {
            pass_for(&m, &rig.repo, &format!("spare{n}"), true);
            let mut hook = rig.asks(&its);
            hook["cwd"] = json!(m);
            for project in [&m, &rig.repo] {
                let said = answer_with(&hook, &rig.fleet(), project, &real_git());
                assert_eq!(said, None, "{m:?}: started in {project:?}");
            }
        }
        assert!(rig.yes(&its), "the project's own session");
    }

    /// Its `.git` names the other's, which doesn't list it.
    #[test]
    fn a_project_in_another_one_that_doesnt_know_it_leaves_the_prompt() {
        let rig = Rig::new(true);
        let its = rig.tree("its");
        for m in inside(&rig) {
            let _ = std::fs::remove_file(m.join(".git"));
            names(&m, &rig.repo.join(".git"));
            let mut hook = rig.asks(&its);
            hook["cwd"] = json!(m);
            for project in [&m, &rig.repo] {
                let said = answer_with(&hook, &rig.fleet(), project, &real_git());
                assert_eq!(said, None, "{m:?}: started in {project:?}");
            }
        }
    }

    /// The path it was started at still reads the same then.
    #[test]
    fn a_start_folder_swapped_for_a_link_leaves_the_prompt() {
        let rig = Rig::new(true);
        let its = rig.tree("its");
        let beside = rig.repo.with_file_name("evil");
        repo(&beside);
        let of_beside = add(&beside, &beside.join(FOLDER).join("tree"));
        let mut started = inside(&rig);
        // Before `beside`, which it lies in.
        started.extend([of_beside, beside]);
        for start in started {
            let mut hook = rig.asks(&its);
            std::fs::rename(&start, start.with_file_name("was")).unwrap();
            for to in [&rig.repo, &rig.at("here"), &its] {
                symlink(to, &start).unwrap();
                for cwd in [&start, to] {
                    hook["cwd"] = json!(cwd);
                    let said = answer_with(&hook, &rig.fleet(), &start, &real_git());
                    assert_eq!(said, None, "{start:?} to {to:?}, in {cwd:?}");
                }
                std::fs::remove_file(&start).unwrap();
            }
            std::fs::rename(start.with_file_name("was"), &start).unwrap();
        }
        assert!(rig.yes(&its), "started in the project");
    }

    #[test]
    fn a_session_started_below_the_top_keeps_its_prompt() {
        let rig = Rig::new(true);
        let hook = rig.asks(&rig.tree("other"));
        let here = rig.at("here");
        for top in [&rig.repo, &here] {
            let sub = top.join("src");
            std::fs::create_dir(&sub).unwrap();
            let said = |project: &Path| answer_with(&hook, &rig.fleet(), project, &real_git());
            assert!(said(top).is_some(), "{top:?}");
            assert_eq!(said(&sub), None, "{sub:?}");
        }
    }

    /// A `.git` folder of the session's making can name another checkout as its own top, where the
    /// other repository lets each worktree have settings (as `git sparse-checkout` does).
    #[test]
    fn a_git_folder_that_names_another_checkout_leaves_the_prompt() {
        for around in [false, true] {
            let rig = Rig::new(true);
            let other = match around {
                false => rig.repo.with_file_name("other"),
                true => rig.repo.parent().unwrap().to_owned(),
            };
            repo(&other);
            git(&other, &["config", "extensions.worktreeConfig", "true"]);
            let its = add(&other, &other.join(FOLDER).join("its"));
            let here = rig.at("here");
            let made = here.join(".git");
            std::fs::remove_file(&made).unwrap();
            std::fs::create_dir(&made).unwrap();
            let theirs = other.join(".git");
            std::fs::copy(theirs.join("HEAD"), made.join("HEAD")).unwrap();
            std::fs::write(made.join("commondir"), format!("{}\n", theirs.display())).unwrap();
            let config = format!("[core]\n\tworktree = {}\n", other.display());
            std::fs::write(made.join("config.worktree"), config).unwrap();
            let hook = rig.asks(&its);
            for project in [&here, &rig.repo, &other] {
                let said = answer_with(&hook, &rig.fleet(), project, &real_git());
                assert_eq!(said, None, "around: {around}, started in {project:?}");
            }
        }
    }

    #[test]
    fn a_session_in_a_worktree_elsewhere_keeps_its_prompt() {
        let rig = Rig::new(true);
        let mut hook = rig.asks(&rig.tree("other"));
        let outside = add(
            &rig.repo,
            &rig.root.path().canonicalize().unwrap().join("out"),
        );
        assert!(rig.said(&hook).is_some());
        let there = answer_with(&hook, &rig.fleet(), &outside, &real_git());
        assert_eq!(there, None, "started there");
        hook["cwd"] = json!(outside);
        assert_eq!(rig.said(&hook), None, "gone there");
    }

    #[test]
    fn a_repository_without_a_checkout_leaves_the_prompt() {
        let rig = Rig::new(true);
        let bare = rig.root.path().canonicalize().unwrap().join("shop.git");
        std::fs::create_dir(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare"]);
        let url = rig.repo.to_str().unwrap();
        git(&bare, &["fetch", "-q", url, "HEAD:refs/heads/main"]);
        let tree = |name: &str| {
            let at = bare.join(FOLDER).join(name);
            git(
                &bare,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    at.to_str().unwrap(),
                    "main",
                ],
            );
            at
        };
        let (here, other) = (tree("here"), tree("other"));
        let mut hook = rig.asks(&other);
        hook["cwd"] = json!(here);
        let said = answer_with(&hook, &rig.fleet(), &here, &real_git());
        assert_eq!(said, None);
    }

    #[test]
    fn a_list_of_projects_covers_those_alone() {
        let list = |names: &[&str]| -> OwnWorktrees {
            OwnWorktrees::Of(names.iter().map(|n| (*n).into()).collect())
        };
        let yes = |on: OwnWorktrees, urls: &[&str]| {
            let rig = Rig::new(on);
            for url in urls {
                git(&rig.repo, &["config", "--add", "remote.origin.url", url]);
            }
            rig.yes(&rig.tree("other"))
        };
        let shop = || list(&["acme/tools", "Acme/Shop"]);
        for url in [
            "https://github.com/acme/shop.git",
            "git@github.com:ACME/shop.git",
            "ssh://git@github.com/acme/shop",
        ] {
            assert!(yes(shop(), &[url]), "{url}");
        }
        for url in [
            "https://github.com/acme/shop2",
            "https://github.com/evil/shop",
            "https://example.com/acme/shop",
            "https://example.com/github.com/acme/shop",
            "/srv/acme/shop",
        ] {
            assert!(!yes(shop(), &[url]), "{url}");
            assert!(yes(true.into(), &[url]), "every project: {url}");
        }
        assert!(!yes(shop(), &[]), "no origin");
        // `agent doctor` says of such a name that it can't be listed.
        let dotted = "https://github.com/acme/.github";
        assert!(!yes(list(&["acme/.github"]), &[dotted]));
        assert!(yes(true.into(), &[dotted]));
        assert!(yes(true.into(), &[]), "every project, no origin");
        let two = ["https://github.com/evil/x", "https://github.com/acme/shop"];
        assert!(!yes(shop(), &two), "two of them");
        assert!(!yes(list(&[]), &["https://github.com/acme/shop"]), "none");
        assert!(!yes(
            list(&["shop", "", "*"]),
            &["https://github.com/acme/shop"]
        ));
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
        // A list, as it is written.
        git(
            &rig.repo,
            &[
                "config",
                "remote.origin.url",
                "https://github.com/acme/shop",
            ],
        );
        for (list, yes) in [
            ("[\"acme/shop\"]", true),
            ("[\"acme/x\"]", false),
            ("[]", false),
            ("\"acme/shop\"", false),
            ("\"true\"", false),
            ("[\"acme/shop\", 1]", false),
            ("1", false),
            ("{ \"acme/shop\" = true }", false),
        ] {
            let on = format!("{off}\n[prompts]\nown_worktrees = {list}\n");
            std::fs::write(&toml, on).unwrap();
            assert_eq!(rig.said(&hook).is_some(), yes, "{list}");
            // Never a reason to refuse the agent's other settings, nor to lose what is written.
            let cfg = AgentConfig::load(&rig.fleet()).expect(list);
            cfg.save(&rig.fleet()).unwrap();
            assert_eq!(AgentConfig::load(&rig.fleet()).unwrap(), cfg, "{list}");
        }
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
