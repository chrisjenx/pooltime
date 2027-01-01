use std::collections::HashMap;
use std::process::Command;

use super::super::{run_pass_with, Extras};
use super::*;
use crate::fleet::agent::config::CacheConfig;

const DAY: Duration = NEWEST_KEPT;
const KIB: u64 = 1024;

/// A machine where `cmds` run in `cwds` and have `open` open.
pub struct Machine {
    pub cwds: Vec<PathBuf>,
    pub cmds: Vec<String>,
    pub open: Option<OpenFiles>,
}

pub fn quiet() -> Machine {
    Machine {
        cwds: vec![],
        cmds: vec![],
        open: Some(OpenFiles::default()),
    }
}

impl Live for Machine {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        Some(self.cwds.clone())
    }
    fn commands(&self) -> Option<Vec<String>> {
        Some(self.cmds.clone())
    }
    fn snapshot(&self) -> live::Snapshot {
        live::Snapshot {
            processes: Some(self.cwds.clone()),
            commands: Some(self.cmds.clone()),
            sessions: Some(vec![]),
            transcripts: Some(vec![]),
        }
    }
    fn open(&self) -> Option<OpenFiles> {
        self.open.clone()
    }
}

pub fn home() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().canonicalize().unwrap();
    (tmp, home)
}

/// `path` (its folders made) with 64 KiB in it, last written `days` ago; so are the folders in
/// `under` that lead to it.
fn put(under: &Path, rel: &str, days: u64) -> PathBuf {
    put_ago(under, rel, DAY * days as u32)
}

pub fn put_ago(under: &Path, rel: &str, ago: Duration) -> PathBuf {
    let path = under.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, vec![1u8; 64 * KIB as usize]).unwrap();
    // A little more than that, so the age is past them by the time it is read.
    let at = SystemTime::now() - ago - Duration::from_secs(60);
    let t = filetime::FileTime::from_system_time(at);
    let mut p = path.as_path();
    while p != under {
        filetime::set_file_times(p, t, t).unwrap();
        p = p.parent().unwrap();
    }
    path
}

fn key(n: u8) -> String {
    format!(".gradle/caches/build-cache-1/{:032x}", n)
}

/// A pass on a full disk (nothing free of `total`) with no repos.
fn pass(home: &Path, live: &dyn Live, total: u64, dry_run: bool) -> PassReport {
    let mut report = PassReport::default();
    let cx = Setup {
        home: Some(home),
        worktrees: &[],
        live,
        now: SystemTime::now(),
        dry_run,
    };
    run(&CleanupConfig::default(), (0, total), &cx, &mut report);
    report
}

const ALL: u64 = 1 << 40;

#[test]
fn half_of_the_disk_is_the_aim() {
    assert_eq!(missing((40, 100), 50), 10);
    assert_eq!(missing((50, 100), 50), 0);
    assert_eq!(missing((70, 100), 50), 0);
    assert_eq!(missing((0, 100), 0), 0, "0 turns it off");
    assert_eq!(missing((0, 100), 500), 90);
}

#[test]
fn nothing_goes_while_enough_is_free() {
    let (_t, home) = home();
    let old = put(&home, &key(1), 30);
    let mut report = PassReport::default();
    let live = quiet();
    let cx = Setup {
        home: Some(&home),
        worktrees: &[],
        live: &live,
        now: SystemTime::now(),
        dry_run: false,
    };
    run(&CleanupConfig::default(), (60, 100), &cx, &mut report);
    assert!(old.exists() && report.old_caches.is_empty());
}

#[test]
fn old_entries_go_even_while_gradle_runs_and_a_days_builds_stay() {
    let (_t, home) = home();
    let old = put(&home, &key(1), 5);
    let mid = put(&home, &key(2), 2);
    let new = put(&home, &key(3), 0);
    let lock = put(&home, ".gradle/caches/build-cache-1/build-cache-1.lock", 9);
    let live = Machine {
        cmds: vec!["java org.gradle.launcher.daemon.bootstrap.GradleDaemon 9.9.2".into()],
        ..quiet()
    };
    let r = pass(&home, &live, ALL, true);
    assert!(old.exists() && r.removed.is_empty(), "a dry run");
    assert_eq!(
        r.old_caches.len(),
        2,
        "one line per age: {:?}",
        r.old_caches
    );
    let r = pass(&home, &live, ALL, false);
    assert!(!old.exists() && !mid.exists() && new.exists() && lock.exists());
    assert_eq!(r.removed, r.old_caches);
    assert_eq!(r.old_caches[0].reason, "1 entry not written to for 3 days");
    assert_eq!(r.old_caches[1].reason, "1 entry not written to for a day");
}

#[test]
fn it_stops_once_enough_is_free_oldest_first() {
    let (_t, home) = home();
    let files: Vec<PathBuf> = (1..=4)
        .map(|n| put(&home, &key(n), 3 + u64::from(n)))
        .collect();
    // Half of 200 KiB is missing: two entries of 64 KiB.
    pass(&home, &quiet(), 200 * KIB, false);
    let left: Vec<bool> = files.iter().map(|f| f.exists()).collect();
    assert_eq!(left, [true, true, false, false]);
}

#[test]
fn what_is_open_or_unknown_stays() {
    let (_t, home) = home();
    let by_path = put(&home, &key(1), 5);
    let by_id = put(&home, &key(2), 5);
    let meta = std::fs::metadata(&by_id).unwrap();
    let live = Machine {
        open: Some(OpenFiles {
            ids: HashSet::from([(meta.dev(), meta.ino())]),
            paths: HashSet::from([by_path.clone()]),
        }),
        ..quiet()
    };
    pass(&home, &live, ALL, false);
    assert!(by_path.exists() && by_id.exists());
    let blind = Machine {
        open: None,
        ..quiet()
    };
    let r = pass(&home, &blind, ALL, false);
    assert!(by_path.exists() && r.skipped.len() == 2, "{:?}", r.skipped);
}

#[test]
fn a_gradle_versions_folder_goes_whole_once_unused() {
    let (_t, home) = home();
    let caches = home.join(".gradle/caches");
    put(&home, ".gradle/caches/9.8.1/transforms/a/out.jar", 5);
    put(&home, ".gradle/caches/9.9.2/transforms/a/out.jar", 5);
    put(&home, ".gradle/caches/9.9.2/fileHashes/fileHashes.lock", 0);
    put(&home, ".gradle/caches/modules-2/files-2.1/a.jar", 50);
    let daemon = Machine {
        cmds: vec!["java GradleDaemon 9.8.1".into()],
        ..quiet()
    };
    pass(&home, &daemon, ALL, false);
    assert!(caches.join("9.8.1").exists(), "its daemon runs");
    let open = Machine {
        open: Some(OpenFiles {
            paths: HashSet::from([caches.join("9.8.1/transforms/a/out.jar")]),
            ..OpenFiles::default()
        }),
        ..quiet()
    };
    pass(&home, &open, ALL, false);
    assert!(caches.join("9.8.1").exists(), "a file in it is open");
    pass(&home, &quiet(), ALL, false);
    let mut left: Vec<String> = children(&caches, true).into_iter().map(|c| c.0).collect();
    left.sort();
    assert_eq!(left, ["9.9.2", "modules-2"], "nothing set aside is left");
    assert!(caches.join("9.9.2/transforms/a/out.jar").exists());
}

/// Nothing runs at the first look; then `cmd` does.
struct Late(std::cell::Cell<bool>, &'static str);

impl Live for Late {
    fn cwds(&self) -> Option<Vec<PathBuf>> {
        Some(vec![])
    }
    fn commands(&self) -> Option<Vec<String>> {
        let started = self.0.replace(true);
        Some(if started { vec![self.1.into()] } else { vec![] })
    }
    fn snapshot(&self) -> live::Snapshot {
        quiet().snapshot()
    }
    fn open(&self) -> Option<OpenFiles> {
        Some(OpenFiles::default())
    }
}

#[test]
fn a_tool_that_starts_meanwhile_keeps_its_folder() {
    let (_t, home) = home();
    let jar = put(&home, ".gradle/caches/9.8.1/transforms/a/out.jar", 5);
    let late = Late(false.into(), "java GradleDaemon 9.8.1");
    pass(&home, &late, ALL, false);
    assert!(jar.exists());
}

#[test]
fn a_cache_with_its_own_cap_keeps_the_folder_around_it() {
    let (_t, home) = home();
    let jar = put(&home, ".gradle/caches/9.8.1/transforms/a/out.jar", 5);
    let policy = CleanupConfig {
        caches: vec![CacheConfig {
            path: "~/.gradle/caches/9.8.1/transforms".into(),
            max_gb: 50.0,
        }],
        ..CleanupConfig::default()
    };
    let live = quiet();
    let cx = Setup {
        home: Some(&home),
        worktrees: &[],
        live: &live,
        now: SystemTime::now(),
        dry_run: false,
    };
    run(&policy, (0, ALL), &cx, &mut PassReport::default());
    assert!(jar.exists());
}

#[test]
fn a_folder_left_set_aside_is_finished() {
    let (_t, home) = home();
    let left = put(&home, ".gradle/caches/.pooltime-old-1-0/a", 0);
    finish_left(&home);
    assert!(!left.parent().unwrap().exists());
}

#[test]
fn xcode_builds_and_homebrew_downloads_go() {
    let (_t, home) = home();
    let derived = put(
        &home,
        "Library/Developer/Xcode/DerivedData/App-abc/Build/x",
        5,
    );
    let bottle = put(&home, "Library/Caches/Homebrew/downloads/0a--gh.tar.gz", 5);
    let busy = Machine {
        cmds: vec![
            "/usr/bin/xcodebuild build".into(),
            "/bin/bash -p /opt/homebrew/Library/Homebrew/brew.sh upgrade".into(),
        ],
        ..quiet()
    };
    pass(&home, &busy, ALL, false);
    assert!(derived.exists() && bottle.exists());
    pass(&home, &quiet(), ALL, false);
    assert!(!derived.exists() && !bottle.exists());
}

#[test]
fn off_and_report_modes_hold() {
    let (_t, home) = home();
    let old = put(&home, &key(1), 5);
    let live = quiet();
    let cx = Setup {
        home: Some(&home),
        worktrees: &[],
        live: &live,
        now: SystemTime::now(),
        dry_run: false,
    };
    let go = |policy: &CleanupConfig| {
        let mut r = PassReport::default();
        run(policy, (0, ALL), &cx, &mut r);
        r
    };
    let r = go(&CleanupConfig {
        report_only: vec!["caches".into()],
        ..CleanupConfig::default()
    });
    assert!(old.exists() && r.removed.is_empty() && r.old_caches.len() == 1);
    for policy in [
        CleanupConfig {
            off: vec!["caches".into()],
            ..CleanupConfig::default()
        },
        CleanupConfig {
            builtin_caches: false,
            ..CleanupConfig::default()
        },
        CleanupConfig {
            keep_free_percent: 0,
            ..CleanupConfig::default()
        },
    ] {
        assert!(go(&policy).old_caches.is_empty() && old.exists());
    }
}

#[test]
fn a_running_gradle_no_longer_keeps_its_build_cache_over_the_cap() {
    let (_t, home) = home();
    let oldest = put(&home, &key(1), 4);
    let old = put(&home, &key(2), 2);
    let new = put(&home, &key(3), 0);
    let policy = CleanupConfig {
        caches: vec![CacheConfig {
            path: "~/.gradle/caches/build-cache-1".into(),
            max_gb: 130.0 / f64::from(1 << 20),
        }],
        ..CleanupConfig::default()
    };
    let live = Machine {
        cmds: vec!["java org.gradle.launcher.daemon.bootstrap.GradleDaemon 9.9.2".into()],
        ..quiet()
    };
    let go = |max_gb: f64| {
        let mut p = policy.clone();
        p.caches[0].max_gb = max_gb;
        run_pass_with(
            &BTreeMap::new(),
            &p,
            Some(&[]),
            &HashMap::new(),
            false,
            SystemTime::now(),
            Some(&home),
            &live,
            &Extras::default(),
        )
    };
    let r = go(policy.caches[0].max_gb);
    assert!(!oldest.exists() && old.exists(), "{:?}", r.old_caches);
    assert!(r.skipped.is_empty(), "{:?}", r.skipped);
    assert!(r.decisions.iter().any(|d| d.cleaner == "caches"));
    go(0.0);
    assert!(!old.exists() && new.exists(), "a day's builds stay");
}

pub fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        // Else a commit leaves git at work in the background, which writes to the repo after a
        // test set the times of its files.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `home`/app with a worktree beside it for each of `names`.
pub fn repo_with(home: &Path, names: &[&str]) -> PathBuf {
    let repo = home.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join(".gitignore"), "target/\nbuild/\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    for name in names {
        let path = home.join(name);
        git(
            &repo,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
    }
    repo
}

#[test]
fn builds_that_are_open_locked_or_unknown_stay_and_a_report_frees_nothing() {
    let (_t, home) = home();
    let repo = repo_with(&home, &["wt"]);
    let wt = home.join("wt");
    let blob = put(&wt, "target/blob", 5);
    let cached = put(&home, &key(1), 5);
    let go = |live: &Machine, policy: &CleanupConfig, total: u64| {
        let wts = worktrees::discover("app", &repo).unwrap();
        assert_eq!(wts.len(), 1);
        let cx = Setup {
            home: Some(&home),
            worktrees: &wts,
            live,
            now: SystemTime::now(),
            dry_run: false,
        };
        run(policy, (0, total), &cx, &mut PassReport::default());
    };
    let no_caches = CleanupConfig {
        off: vec!["caches".into()],
        ..CleanupConfig::default()
    };
    let open = |open| Machine { open, ..quiet() };
    go(&open(None), &no_caches, ALL);
    assert!(blob.exists(), "open files unknown");
    let paths = HashSet::from([blob.clone()]);
    let held = OpenFiles {
        paths,
        ..OpenFiles::default()
    };
    go(&open(Some(held)), &no_caches, ALL);
    assert!(blob.exists(), "open");
    git(&repo, &["worktree", "lock", wt.to_str().unwrap()]);
    go(&quiet(), &no_caches, ALL);
    assert!(blob.exists(), "locked");
    git(&repo, &["worktree", "unlock", wt.to_str().unwrap()]);
    // 50 KiB is missing, less than the cache entry that is only reported.
    let report_caches = CleanupConfig {
        report_only: vec!["caches".into()],
        ..CleanupConfig::default()
    };
    go(&quiet(), &report_caches, 100 * KIB);
    assert!(cached.exists() && !blob.exists());
    let env = put(&wt, "build/x/.env", 5);
    go(&quiet(), &no_caches, ALL);
    assert!(env.exists(), "a file of this machine's own");
}

#[test]
fn unmerged_worktrees_of_every_repo_lose_old_build_output_only() {
    let (_t, home) = home();
    let repo = repo_with(&home, &["idle", "used"]);
    let idle = home.join("idle");
    let old = put(&idle, "target/debug/deep/er/still/here/blob", 5);
    let new = put(&idle, "app/build/blob", 0);
    std::fs::write(idle.join("notes.txt"), "mine").unwrap();
    let used = put(&home.join("used"), "target/blob", 5);
    let main = put(&repo, "target/blob", 5);
    let live = Machine {
        cwds: vec![home.join("used")],
        ..quiet()
    };
    let disk = || Some((0, ALL));
    let more = vec![("app".to_owned(), repo.clone())];
    let go = |disk: Option<&dyn Fn() -> Option<Disk>>| {
        run_pass_with(
            &BTreeMap::new(),
            &CleanupConfig::default(),
            Some(&live.cwds),
            &HashMap::new(),
            false,
            SystemTime::now(),
            Some(&home),
            &live,
            &Extras {
                more_repos: more.clone(),
                disk,
                ..Extras::default()
            },
        )
    };
    assert!(go(None).removed.is_empty() && old.exists());
    let r = go(Some(&disk));
    assert!(!idle.join("target").exists(), "{:?}", r.builds);
    assert!(new.exists() && idle.join("notes.txt").exists());
    assert!(used.exists(), "a process works in that worktree");
    assert!(main.exists(), "a main checkout keeps its builds");
    assert_eq!(r.removed.len(), 1);
    assert_eq!(
        r.removed[0].reason,
        "build output not written to for 3 days"
    );
}

#[test]
fn downloads_go_after_a_month_unless_their_tool_runs() {
    let (_t, home) = home();
    let spm = "Library/Caches/org.swift.swiftpm";
    let swift = [
        put(&home, &format!("{spm}/repositories/dep-1/HEAD"), 31),
        put(&home, &format!("{spm}/artifacts/a_zip"), 31),
    ];
    let yarn = put(&home, ".cache/yarn/v6/npm-a/package.json", 31);
    let stay = [
        put(&home, &format!("{spm}/repositories/dep-2/HEAD"), 29),
        put(&home, &format!("{spm}/manifests/manifest.db"), 90),
        put(&home, ".cache/yarn/other/a", 90),
        put(&home, ".cache/uv/archive-v0/a", 90),
        put(&home, ".npm/_npx/0123456789abcdef/node_modules/a/a.js", 90),
    ];
    let all = || swift.iter().chain([&yarn]);
    let runs = |cmd: &str| Machine {
        cmds: vec![cmd.into()],
        ..quiet()
    };
    let r = pass(&home, &quiet(), ALL, true);
    assert_eq!(r.old_caches.len(), 3, "{:?}", r.old_caches);
    assert!(all().all(|p| p.exists()));
    for cmd in [
        "node /opt/homebrew/bin/yarn install",
        "node .yarn/releases/yarn-1.22.22.cjs install",
    ] {
        assert!(yarn_runs(cmd), "{cmd}");
    }
    for cmd in ["swift-build -c release", "/x/usr/bin/sourcekit-lsp"] {
        assert!(swift_runs(cmd), "{cmd}");
    }
    assert!(!yarn_runs("vim yarn.lock") && !swift_runs("swiftly-named"));
    pass(&home, &runs("swift build"), ALL, false);
    assert!(swift.iter().all(|p| p.exists()) && !yarn.exists());
    pass(&home, &runs("yarn"), ALL, false);
    assert!(all().all(|p| !p.exists()));
    assert!(stay.iter().all(|p| p.exists()));
}

#[test]
fn what_takes_the_space_is_listed_largest_first() {
    let (_t, home) = home();
    put(&home, ".gradle/caches/a", 0);
    put(&home, ".gradle/daemon/b", 0);
    put(&home, "git/app/.claude/worktrees/w/c", 0);
    let go = |policy: &CleanupConfig| {
        measure(
            &home,
            &[home.join("git/app")],
            &[home.join(".claude")],
            policy,
        )
    };
    let uses = go(&CleanupConfig::default());
    let names: Vec<&str> = uses.iter().map(|u| u.name.as_str()).collect();
    assert_eq!(names, ["Gradle", "Worktrees"]);
    assert!(uses[0].bytes >= 128 * KIB && uses[0].trimmed && uses[1].trimmed);
    // What a machine doesn't clean isn't said to go by itself.
    let off = CleanupConfig {
        off: vec!["caches".into()],
        ..CleanupConfig::default()
    };
    let uses = go(&off);
    assert!(!uses[0].trimmed && uses[1].trimmed);
    let off = CleanupConfig {
        enabled: false,
        ..CleanupConfig::default()
    };
    assert!(go(&off).iter().all(|u| !u.trimmed));
    // Without the built-in caches only a configured one goes.
    let own = |caches: Vec<CacheConfig>| CleanupConfig {
        builtin_caches: false,
        caches,
        ..CleanupConfig::default()
    };
    assert!(!go(&own(Vec::new()))[0].trimmed);
    let cap = CacheConfig {
        path: "~/.gradle/caches/build-cache-1".into(),
        max_gb: 5.0,
    };
    assert!(go(&own(vec![cap]))[0].trimmed);
    // Old toolchains go however much is free.
    put(&home, ".konan/a", 0);
    let any_space = CleanupConfig {
        keep_free_percent: 0,
        ..CleanupConfig::default()
    };
    let uses = go(&any_space);
    let trimmed = |name: &str| uses.iter().find(|u| u.name == name).unwrap().trimmed;
    assert!(trimmed("Kotlin/Native"));
}
