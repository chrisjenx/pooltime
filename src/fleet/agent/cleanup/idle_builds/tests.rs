use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::super::headroom::tests::{git, home, put_ago, repo_with};
use super::super::open_files::OpenFiles;
use super::super::{live, run_pass_with, Extras, Live, Others, PassReport};
use super::*;
use crate::fleet::agent::config::{CleanupConfig, CleanupMode};
use crate::fleet::proto::{SessionInfo, SessionState};

const HOUR: Duration = Duration::from_secs(3600);

/// A machine whose programs other than Claude Code are `others`, and where Claude Code itself
/// also works in `claude`.
struct Machine {
    claude: Vec<PathBuf>,
    others: Option<Others>,
    sessions: Option<Vec<SessionInfo>>,
    transcripts: Option<Vec<live::TranscriptHit>>,
    open: Option<OpenFiles>,
    /// Written to when open files are listed: a build that runs while the pass looks.
    builds: Option<PathBuf>,
}

fn quiet() -> Machine {
    Machine {
        claude: vec![],
        others: Some(Others::default()),
        sessions: Some(vec![]),
        transcripts: Some(vec![]),
        open: Some(OpenFiles::default()),
        builds: None,
    }
}

/// A repo whose worktree `wt` has a Cargo project, and `wt`.
fn cargo_project(home: &Path) -> (PathBuf, PathBuf) {
    let repo = repo_with(home, &["wt"]);
    let wt = home.join("wt");
    std::fs::write(wt.join("Cargo.toml"), "").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-qm", "project"]);
    (repo, wt)
}

impl Live for Machine {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        let mut all = self.others.clone()?.cwds;
        all.extend(self.claude.clone());
        Some(all)
    }
    fn commands(&self) -> Option<Vec<String>> {
        Some(self.others.clone()?.commands)
    }
    fn others(&self) -> Option<Others> {
        self.others.clone()
    }
    fn snapshot(&self) -> live::Snapshot {
        live::Snapshot {
            processes: self.cwds(),
            commands: self.commands(),
            sessions: self.sessions.clone(),
            transcripts: self.transcripts.clone(),
        }
    }
    fn open(&self) -> Option<OpenFiles> {
        if let Some(f) = &self.builds {
            std::fs::write(f, "new").unwrap();
        }
        self.open.clone()
    }
}

/// A pass over `repo` with half a terabyte free: nothing goes for the sake of space.
fn pass(repo: &Path, home: &Path, live: &Machine, policy: &CleanupConfig) -> PassReport {
    run_pass_with(
        &BTreeMap::from([("app".to_owned(), repo.to_str().unwrap().to_owned())]),
        policy,
        live.cwds().as_deref(),
        &HashMap::new(),
        false,
        SystemTime::now(),
        Some(home),
        live,
        &Extras::default(),
    )
}

fn after(hours: u64) -> CleanupConfig {
    CleanupConfig {
        build_output_hours: hours,
        ..CleanupConfig::default()
    }
}

/// A session listed in `wt`, that asks its user something.
fn waits_in(wt: &Path) -> SessionInfo {
    SessionInfo {
        session_id: "s1".into(),
        name: "s1".into(),
        cwd: wt.to_string_lossy().into_owned(),
        state: SessionState::Blocked,
        ..SessionInfo::default()
    }
}

fn wrote_in(wt: &Path) -> live::TranscriptHit {
    live::TranscriptHit {
        session_id: "s1".into(),
        project_dir: "elsewhere".into(),
        cwds: Some(vec![wt.to_path_buf()]),
        written: SystemTime::now() - 2 * HOUR,
    }
}

#[test]
fn an_unmerged_worktree_loses_build_output_nothing_wrote_to_for_the_hours_set() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    for module in ["app", "lib"] {
        std::fs::create_dir_all(wt.join(module)).unwrap();
        std::fs::write(wt.join(module).join("build.gradle"), "").unwrap();
    }
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-qm", "modules"]);
    put_ago(&wt, "target/debug/deep/er/still/here/blob", 13 * HOUR);
    put_ago(&wt, "app/build/blob", 13 * HOUR);
    let new = put_ago(&wt, "lib/build/blob", 11 * HOUR);
    std::fs::write(wt.join("notes.txt"), "mine").unwrap();
    let main = put_ago(&repo, "target/blob", 13 * HOUR);
    let r = pass(&repo, &home, &quiet(), &CleanupConfig::default());
    assert!(r.removed.is_empty(), "off unless set: {:?}", r.removed);
    let r = pass(&repo, &home, &quiet(), &after(12));
    assert!(!wt.join("target").exists() && !wt.join("app/build").exists());
    assert!(new.exists() && wt.join("notes.txt").exists());
    assert!(main.exists(), "a main checkout keeps its builds");
    assert_eq!(r.removed.len(), 2, "{:?}", r.removed);
    assert!(r.errors.is_empty(), "{:?}", r.errors);
    assert_eq!(
        r.removed[0].reason,
        "build output not written to for 12 hours"
    );
    assert!(r.removed[0].bytes >= 64 * 1024);
    let left = repo.join(".git/worktrees/wt");
    let mut names = std::fs::read_dir(left).unwrap().flatten();
    assert!(!names.any(|e| e.file_name().to_string_lossy().starts_with(ASIDE)));
}

#[test]
fn the_worktree_looks_as_untouched_as_before() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    put_ago(&wt, "target/blob", 13 * HOUR);
    let then = filetime::FileTime::from_system_time(SystemTime::now() - 40 * HOUR);
    filetime::set_file_mtime(&wt, then).unwrap();
    pass(&repo, &home, &quiet(), &after(12));
    assert!(!wt.join("target").exists());
    let meta = std::fs::metadata(&wt).unwrap();
    let now = filetime::FileTime::from_last_modification_time(&meta);
    assert_eq!(now.unix_seconds(), then.unix_seconds());
}

#[test]
fn a_session_that_only_sits_there_keeps_no_build_output() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    put_ago(&wt, "target/blob", 13 * HOUR);
    let me = std::process::id();
    let lock = format!("claude session s1 (pid {me})");
    git(
        &repo,
        &["worktree", "lock", "--reason", &lock, wt.to_str().unwrap()],
    );
    let live = Machine {
        claude: vec![wt.clone()],
        sessions: Some(vec![waits_in(&wt)]),
        ..quiet()
    };
    pass(&repo, &home, &live, &after(12));
    assert!(!wt.join("target").exists());
    assert!(wt.join(".git").exists(), "the worktree itself stays");
}

#[test]
fn anything_at_work_there_or_unknown_keeps_it() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    let blob = put_ago(&wt, "target/blob", 13 * HOUR);
    let others = |cwds: Vec<PathBuf>, commands: Vec<String>| Machine {
        others: Some(Others {
            cwds,
            commands,
            ..Others::default()
        }),
        ..quiet()
    };
    let held = OpenFiles {
        paths: HashSet::from([blob.clone()]),
        ..OpenFiles::default()
    };
    let named = format!("node {}/server.js", wt.display());
    let cases = [
        ("a program works there", others(vec![wt.clone()], vec![])),
        ("a program names it", others(vec![], vec![named])),
        (
            "a session wrote there two hours ago",
            Machine {
                transcripts: Some(vec![wrote_in(&wt)]),
                ..quiet()
            },
        ),
        (
            "so did one of a profile the agent doesn't serve",
            Machine {
                others: Some(Others {
                    transcripts: vec![wrote_in(&wt)],
                    ..Others::default()
                }),
                ..quiet()
            },
        ),
        (
            "a file in it is open",
            Machine {
                open: Some(held),
                ..quiet()
            },
        ),
        (
            "processes unknown",
            Machine {
                others: None,
                ..quiet()
            },
        ),
        (
            "sessions unknown",
            Machine {
                sessions: None,
                ..quiet()
            },
        ),
        (
            "conversations unknown",
            Machine {
                transcripts: None,
                ..quiet()
            },
        ),
        (
            "open files unknown",
            Machine {
                open: None,
                ..quiet()
            },
        ),
    ];
    for (what, live) in &cases {
        let r = pass(&repo, &home, live, &after(12));
        assert!(blob.exists() && r.removed.is_empty(), "{what}");
    }
    let path = wt.to_str().unwrap();
    let left = crate::fleet::agent::moves::git::LEFT_LOCK;
    for lock in [
        &["worktree", "lock"][..],
        &["worktree", "lock", "--reason", left],
    ] {
        git(&repo, &[lock, &[path]].concat());
        pass(&repo, &home, &quiet(), &after(12));
        assert!(blob.exists(), "{lock:?}");
        git(&repo, &["worktree", "unlock", path]);
    }
    let builds = Some(blob.with_file_name("made-meanwhile"));
    let live = Machine { builds, ..quiet() };
    pass(&repo, &home, &live, &after(12));
    assert!(blob.exists(), "a build ran while the pass looked");
}

#[test]
fn work_that_only_looks_like_build_output_stays() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    std::fs::write(wt.join("package.json"), "{}").unwrap();
    let source = wt.join("src/com/acme");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("Main.kt"), "").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-qm", "sources"]);
    // A package an ignore rule happens to match.
    let package = put_ago(&wt, "src/com/acme/build/Planner.kt", 13 * HOUR);
    let env = put_ago(&wt, "build/config/.env", 13 * HOUR);
    // A checkout with a commit nobody else has, deep inside.
    let deep = wt.join("target/gopath/src/example.com/org/lib");
    std::fs::create_dir_all(&deep).unwrap();
    git(&deep, &["init", "-q"]);
    std::fs::write(deep.join("lib.go"), "mine").unwrap();
    git(&deep, &["add", "."]);
    git(&deep, &["commit", "-qm", "mine"]);
    let old = filetime::FileTime::from_system_time(SystemTime::now() - 13 * HOUR);
    for d in folders(&wt.join("target")).unwrap() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            filetime::set_file_mtime(e.path(), old).unwrap();
        }
    }
    filetime::set_file_mtime(wt.join("target"), old).unwrap();
    let due = |rel: &str| last_write(&wt.join(rel), SystemTime::now(), 12 * HOUR).is_some();
    assert!(due("target") && due("build") && due("src/com/acme/build"));
    let r = pass(&repo, &home, &quiet(), &after(12));
    assert!(package.exists() && env.exists() && deep.join("lib.go").exists());
    assert!(r.removed.is_empty() && r.errors.is_empty(), "{r:?}");
}

#[test]
fn a_package_checked_out_by_a_build_goes_with_it() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    std::fs::write(wt.join("build.gradle.kts"), "").unwrap();
    git(&wt, &["add", "."]);
    git(&wt, &["commit", "-qm", "gradle"]);
    let package = wt.join("build/kotlin/swiftPMCheckouts/0a1b/checkouts/lib");
    std::fs::create_dir_all(&package).unwrap();
    git(&package, &["init", "-q"]);
    std::fs::write(package.join("lib.swift"), "").unwrap();
    git(&package, &["add", "."]);
    git(&package, &["commit", "-qm", "1.0"]);
    git(&package, &["tag", "1.0"]);
    let old = filetime::FileTime::from_system_time(SystemTime::now() - 13 * HOUR);
    for d in folders(&wt.join("build")).unwrap() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            filetime::set_file_mtime(e.path(), old).unwrap();
        }
    }
    filetime::set_file_mtime(wt.join("build"), old).unwrap();
    let r = pass(&repo, &home, &quiet(), &after(12));
    assert!(!wt.join("build").exists(), "{r:?}");
}

#[test]
fn read_only_folders_go_too() {
    use std::os::unix::fs::PermissionsExt;
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    let blob = put_ago(&wt, "target/mod/lib/blob", 13 * HOUR);
    for d in [blob.parent().unwrap(), &wt.join("target/mod")] {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let r = pass(&repo, &home, &quiet(), &after(12));
    assert!(!wt.join("target").exists());
    assert_eq!((r.removed.len(), r.errors.len()), (1, 0), "{:?}", r.errors);
    git(
        &repo,
        &["worktree", "remove", "--force", wt.to_str().unwrap()],
    );
}

#[test]
fn it_is_held_back_as_build_output_is() {
    let (_t, home) = home();
    let (repo, wt) = cargo_project(&home);
    let blob = put_ago(&wt, "target/blob", 13 * HOUR);
    let ways = [
        CleanupConfig {
            build_output: false,
            ..after(12)
        },
        CleanupConfig {
            off: vec!["build-output".into()],
            ..after(12)
        },
        CleanupConfig {
            mode: CleanupMode::Report,
            ..after(12)
        },
    ];
    for policy in &ways {
        let r = pass(&repo, &home, &quiet(), policy);
        assert!(blob.exists() && r.removed.is_empty());
        let listed = usize::from(policy.mode == CleanupMode::Report);
        assert_eq!(r.builds.len(), listed, "{:?}", r.builds);
    }
}

#[test]
fn what_a_stopped_pass_left_set_aside_goes() {
    let (_t, home) = home();
    let repo = repo_with(&home, &["wt"]);
    let aside = repo.join(".git/worktrees/wt").join(format!("{ASIDE}1-0"));
    std::fs::create_dir_all(aside.join("debug")).unwrap();
    pass(&repo, &home, &quiet(), &CleanupConfig::default());
    assert!(!aside.exists(), "also where the setting is off by now");
    assert!(repo.join(".git/worktrees/wt/HEAD").exists());
}
