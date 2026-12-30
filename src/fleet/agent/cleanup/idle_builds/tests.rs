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
}

fn quiet() -> Machine {
    Machine {
        claude: vec![],
        others: Some(Others::default()),
        sessions: Some(vec![]),
        transcripts: Some(vec![]),
        open: Some(OpenFiles::default()),
    }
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
    let repo = repo_with(&home, &["wt"]);
    let wt = home.join("wt");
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
    let names = std::fs::read_dir(left).unwrap().flatten();
    assert!(!names
        .into_iter()
        .any(|e| e.file_name().to_string_lossy().starts_with(ASIDE)));
}

#[test]
fn the_worktree_looks_as_untouched_as_before() {
    let (_t, home) = home();
    let repo = repo_with(&home, &["wt"]);
    let wt = home.join("wt");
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
    let repo = repo_with(&home, &["wt"]);
    let wt = home.join("wt");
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
    let repo = repo_with(&home, &["wt"]);
    let wt = home.join("wt");
    let blob = put_ago(&wt, "target/blob", 13 * HOUR);
    let others = |cwds: Vec<PathBuf>, commands: Vec<String>| Machine {
        others: Some(Others { cwds, commands }),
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
    git(&repo, &["worktree", "lock", wt.to_str().unwrap()]);
    pass(&repo, &home, &quiet(), &after(12));
    assert!(blob.exists(), "locked by hand");
}

#[test]
fn it_is_held_back_as_build_output_is() {
    let (_t, home) = home();
    let repo = repo_with(&home, &["wt"]);
    let wt = home.join("wt");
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
    pass(&repo, &home, &quiet(), &after(12));
    assert!(!aside.exists());
    assert!(repo.join(".git/worktrees/wt/HEAD").exists());
}
