//! What builds leave behind and nothing reads again, however much of the disk is free: the logs
//! of Gradle daemons that ended, Gradle's own scratch folder, and the memory dumps of Java
//! programs that ran out of it (gigabytes each). Only plain files, and none that a process has
//! open or names, or whose process still runs. And the Kotlin/Native toolchains of versions that
//! no build used for a month, each a folder that Gradle downloads again when one does.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::headroom::{
    cache_dir, children, last_write, trim_units, Guard, Unit, FETCHED_KEPT, NEWEST_KEPT,
};
use super::worktrees::Worktree;
use super::{Live, PassReport};
use crate::fleet::git::git_out;

/// How long after its last write the log of a daemon that ended goes.
const ENDED_FOR: Duration = Duration::from_secs(3600);

/// Where Kotlin/Native keeps its toolchains.
pub(super) const KONAN: &str = ".konan";

pub struct Setup<'a> {
    pub home: &'a Path,
    /// The system's temporary folders.
    pub temp: &'a [PathBuf],
    /// The worktrees that stay; a build started in one, or in its main checkout, dumps there.
    pub worktrees: &'a [Worktree],
    pub live: &'a dyn Live,
    pub now: SystemTime,
    pub dry_run: bool,
}

/// The process a Java memory dump (`java_pid<N>.hprof`) is of.
fn dumped(name: &str) -> Option<u32> {
    let pid = name.strip_prefix("java_pid")?.strip_suffix(".hprof")?;
    pid.parse().ok()
}

fn logged(name: &str) -> Option<u32> {
    let pid = name.strip_prefix("daemon-")?.strip_suffix(".out.log")?;
    pid.parse().ok()
}

/// This user's files in `dir` that `pid_of` gives a process for.
fn of_processes(dir: &Path, pid_of: fn(&str) -> Option<u32>) -> Vec<Unit> {
    let unit = |(name, path): (String, PathBuf)| {
        let own = std::fs::symlink_metadata(&path).ok()?.uid() == crate::fsutil::uid();
        own.then_some(Unit {
            guard: Guard::Pid(pid_of(&name)?),
            cache: dir.to_path_buf(),
            path,
        })
    };
    children(dir, false).into_iter().filter_map(unit).collect()
}

/// The Kotlin/Native toolchains in `home`, each a version's. Every build with one writes its
/// `.lock`; without that file nothing says when it was last used, and it isn't listed. Not what they
/// share (`dependencies`): Kotlin/Native notes what it unpacked there in a file of its own.
fn toolchains(home: &Path) -> Vec<Unit> {
    let Some(dir) = cache_dir(home, KONAN) else {
        return Vec::new();
    };
    let used = |p: &Path| std::fs::symlink_metadata(p.join(".lock")).is_ok_and(|m| m.is_file());
    children(&dir, true)
        .into_iter()
        .filter(|(name, path)| name.starts_with("kotlin-native-") && used(path))
        .map(|(_, path)| Unit {
            path,
            cache: dir.clone(),
            guard: Guard::None,
        })
        .collect()
}

/// The dumps in `dir`, a checkout: none that git tracks.
fn dumps_in_checkout(dir: &Path) -> Vec<Unit> {
    let mut dumps = of_processes(dir, dumped);
    dumps.retain(|u| {
        let name = u.path.file_name().and_then(|n| n.to_str());
        let tracked = name.and_then(|n| git_out(dir, &["ls-files", "--", n]));
        tracked.is_some_and(|t| t.trim().is_empty())
    });
    dumps
}

/// Delete them all.
pub fn run(cx: &Setup<'_>, report: &mut PassReport) {
    let versions: Vec<PathBuf> = cache_dir(cx.home, ".gradle/daemon")
        .map(|d| children(&d, true).into_iter().map(|c| c.1).collect())
        .unwrap_or_default();
    let logs = versions.iter().flat_map(|d| of_processes(d, logged));
    let checkouts: BTreeSet<&PathBuf> = (cx.worktrees.iter())
        .flat_map(|w| [&w.path, &w.repo_path])
        .collect();
    let home = cx.home.to_path_buf();
    let dumps = (versions.iter().chain(cx.temp).chain([&home]))
        .flat_map(|d| of_processes(d, dumped))
        .chain(checkouts.into_iter().flat_map(|d| dumps_in_checkout(d)))
        // Each is listed by itself, not as its folder.
        .map(|u| Unit {
            cache: u.path.clone(),
            ..u
        });
    let scratch = cache_dir(cx.home, ".gradle/.tmp")
        .into_iter()
        .flat_map(|d| {
            let unit = |path| Unit {
                path,
                cache: d.clone(),
                guard: Guard::None,
            };
            let files = children(&d, false).into_iter();
            files.map(|(_, p)| unit(p)).collect::<Vec<_>>()
        });
    let kinds: [(Vec<Unit>, Duration, &str); 4] = [
        (logs.collect(), ENDED_FOR, "of Gradle daemons that ended"),
        // Somebody may be looking into why it ran out of memory.
        (
            dumps.collect(),
            NEWEST_KEPT,
            "with the memory of a program that ended",
        ),
        (scratch.collect(), NEWEST_KEPT, "not written to for a day"),
        (
            toolchains(cx.home),
            FETCHED_KEPT,
            "of Kotlin/Native that no build used for 30 days",
        ),
    ];
    for (units, age, why) in kinds {
        let old = |u: Unit| Some((last_write(&u.path, cx.now, age)?, u));
        let go = units.into_iter().filter_map(old).collect();
        let (done, _) = trim_units(go, u64::MAX, age, why, cx.dry_run, cx.now, cx.live, report);
        for c in done {
            if !cx.dry_run {
                tracing::info!(path = %c.path, bytes = c.bytes, reason = %c.reason, "removed leftovers");
                report.removed.push(c.clone());
            }
            report.old_caches.push(c);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::headroom::tests::{home, put_ago, quiet, Machine};
    use super::*;
    use crate::fleet::agent::cleanup::open_files::OpenFiles;
    use crate::fleet::agent::worktrees::tests::safe;

    const GONE: u32 = 99_999_999;
    const HOUR: Duration = Duration::from_secs(3600);

    fn clean(home: &Path, wts: &[Worktree], live: &dyn Live, dry_run: bool) -> PassReport {
        let mut report = PassReport::default();
        let temp = [home.join("tmp")];
        let cx = Setup {
            home,
            temp: &temp,
            worktrees: wts,
            live,
            now: SystemTime::now(),
            dry_run,
        };
        run(&cx, &mut report);
        report
    }

    #[test]
    fn what_ended_processes_left_goes() {
        let (_t, home) = home();
        let mine = std::process::id();
        let put = |rel: &str, ago: Duration| put_ago(&home, rel, ago);
        let log = |pid: u32| format!(".gradle/daemon/9.9.2/daemon-{pid}.out.log");
        let dump = |dir: &str, pid: u32| format!("{dir}java_pid{pid}.hprof");
        let go = [
            put(&log(GONE), 2 * HOUR),
            put(&dump("", GONE), 25 * HOUR),
            put(&dump("tmp/", GONE), 25 * HOUR),
            put(&dump(".gradle/daemon/9.9.2/", GONE), 25 * HOUR),
            put(".gradle/.tmp/gradle-worker-classpath1txt", 25 * HOUR),
        ];
        let stay = [
            put(&log(mine), 50 * HOUR),
            put(&log(GONE - 1), HOUR / 2),
            put(".gradle/daemon/9.9.2/registry.bin", 50 * HOUR),
            put(&dump("tmp/", mine), 50 * HOUR),
            put(&dump("tmp/", GONE - 1), 23 * HOUR),
            put("tmp/other.hprof", 50 * HOUR),
            put(&dump("heap-dumps/", GONE), 50 * HOUR),
            put(".gradle/.tmp/gradle-worker-classpath2txt", 23 * HOUR),
            put(".gradle/.tmp/jdks/one", 50 * HOUR),
        ];
        let named = put(".gradle/.tmp/gradle-worker-classpath3txt", 50 * HOUR);
        let open = put(&dump("tmp/", GONE - 2), 50 * HOUR);
        let other_way = put(&dump("tmp/", GONE - 3), 50 * HOUR);
        let busy = Machine {
            cmds: vec![
                format!("java @{}", named.display()),
                format!("ParseHeapDump.sh /other/way/java_pid{}.hprof", GONE - 3),
            ],
            open: Some(OpenFiles {
                paths: [open.clone()].into(),
                ..OpenFiles::default()
            }),
            ..quiet()
        };
        let dry = clean(&home, &[], &busy, true);
        assert!(dry.removed.is_empty() && go.iter().all(|p| p.exists()));
        assert_eq!(dry.old_caches.len(), 5, "{:?}", dry.old_caches);
        let unknown = Machine {
            open: None,
            ..quiet()
        };
        assert!(clean(&home, &[], &unknown, false).removed.is_empty());

        let done = clean(&home, &[], &busy, false);
        assert!(done.errors.is_empty(), "{:?}", done.errors);
        assert!(go.iter().all(|p| !p.exists()), "{:?}", done.removed);
        for p in stay.iter().chain([&named, &open, &other_way]) {
            assert!(p.exists(), "{}", p.display());
        }
    }

    #[test]
    fn a_toolchain_no_build_used_for_a_month_goes_whole() {
        let (_t, home) = home();
        let day = 24 * HOUR;
        let toolchain = |version: &str, lock: Option<u32>| {
            let rel = format!(".konan/kotlin-native-prebuilt-macos-aarch64-{version}");
            put_ago(&home, &format!("{rel}/klib/cache/a"), 90 * day);
            if let Some(days) = lock {
                let lock = home.join(&rel).join(".lock");
                std::fs::write(&lock, "").unwrap();
                let at = SystemTime::now() - days * day - HOUR;
                filetime::set_file_mtime(&lock, at.into()).unwrap();
                filetime::set_file_mtime(home.join(&rel), at.into()).unwrap();
            }
            home.join(rel)
        };
        let old = toolchain("2.3.0", Some(31));
        let in_use = [
            toolchain("2.4.0", Some(29)),
            toolchain("2.4.10", None),
            toolchain("2.2.0", Some(60)),
            toolchain("2.2.10", Some(60)),
        ];
        let shared = put_ago(&home, ".konan/dependencies/llvm-1/bin/clang", 90 * day);
        let busy = Machine {
            cmds: vec![format!(
                "java -cp {}/konan/lib/a.jar K",
                in_use[2].display()
            )],
            open: Some(OpenFiles {
                paths: [in_use[3].join("klib/cache/a")].into(),
                ..OpenFiles::default()
            }),
            ..quiet()
        };
        assert_eq!(clean(&home, &[], &busy, true).old_caches.len(), 1);
        assert!(old.exists());
        let done = clean(&home, &[], &busy, false);
        assert!(!old.exists(), "{:?}", done.errors);
        assert_eq!(done.removed.len(), 1, "{:?}", done.removed);
        assert!(in_use.iter().all(|t| t.join("klib/cache/a").exists()) && shared.exists());
    }

    #[test]
    fn a_pass_does_it_as_the_modes_say() {
        use crate::fleet::agent::cleanup::{run_pass_with, temp, Extras};
        use crate::fleet::agent::config::{CleanupConfig, CleanupMode};
        let (_t, home) = home();
        let files = || {
            [
                put_ago(&home, "tmp/java_pid99999999.hprof", 50 * HOUR),
                put_ago(&home, ".gradle/.tmp/a", 50 * HOUR),
            ]
        };
        let pass = |policy: &CleanupConfig, temp_mode: CleanupMode, dry_run: bool| {
            let there = files();
            let extras = Extras {
                temp: Some(temp::Setup {
                    mode: temp_mode,
                    roots: vec![home.join("tmp")],
                    min_age: 400 * NEWEST_KEPT,
                    repo_age: None,
                    keep: vec![],
                }),
                ..Extras::default()
            };
            run_pass_with(
                &Default::default(),
                policy,
                Some(&[]),
                &Default::default(),
                dry_run,
                SystemTime::now(),
                Some(&home),
                &quiet(),
                &extras,
            );
            there.map(|p| p.exists())
        };
        let on = CleanupConfig::default();
        let caches = || vec!["caches".to_owned()];
        let off = CleanupConfig {
            off: caches(),
            ..on.clone()
        };
        let report = CleanupConfig {
            report_only: caches(),
            ..on.clone()
        };
        let own_only = CleanupConfig {
            builtin_caches: false,
            ..on.clone()
        };
        for policy in [&off, &report, &own_only] {
            assert_eq!(pass(policy, CleanupMode::On, false), [true, true]);
        }
        assert_eq!(pass(&on, CleanupMode::On, true), [true, true]);
        assert_eq!(pass(&on, CleanupMode::Report, false), [true, false]);
        assert_eq!(pass(&on, CleanupMode::On, false), [false, false]);
    }

    #[test]
    fn a_dump_in_a_checkout_goes_unless_git_tracks_it_and_leaves_its_clock_alone() {
        let (_t, home) = home();
        let repo = home.join("app");
        let tracked = put_ago(&home, "app/java_pid99999998.hprof", 50 * HOUR);
        let git = |args: &[&str]| assert!(git_out(&repo, args).is_some(), "{args:?}");
        git(&["init", "-q"]);
        git(&["add", "."]);
        let dump = put_ago(&home, &format!("app/java_pid{GONE}.hprof"), 50 * HOUR);
        let wt = Worktree {
            path: repo.clone(),
            repo_path: repo.clone(),
            ..safe()
        };
        clean(&home, &[wt], &quiet(), false);
        assert!(!dump.exists() && tracked.exists());
        let written = std::fs::metadata(&repo).unwrap().modified().unwrap();
        assert!(written.elapsed().unwrap() > 49 * HOUR);
    }
}
