use super::*;
use crate::fleet::agent::cleanup::live::{Snapshot, TranscriptHit};
use crate::fleet::agent::cleanup::log::{Action, Decision};
use crate::fleet::agent::cleanup::open_files;
use crate::fleet::agent::cleanup::registry::{self, Tier};
use crate::fleet::agent::config::CleanupMode;
use crate::fleet::proto::SessionInfo;
use rustix::fs::FlockOperation;
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::time::SystemTime;

const DAY: Duration = Duration::from_secs(86_400);

/// A temporary folder of our own standing in for the system's. A file's status change time
/// can't be set, so the passes run eight days from now instead: what a test makes is old by
/// then unless it is stamped otherwise.
struct Fix {
    _tmp: tempfile::TempDir,
    outside: PathBuf,
    root: PathBuf,
    now: SystemTime,
}

impl Fix {
    fn new() -> Fix {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap();
        let (root, outside) = (top.join("T"), top.join("outside"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        Fix {
            _tmp: tmp,
            outside,
            root,
            now: SystemTime::now() + 8 * DAY,
        }
    }

    fn file(&self, rel: &str) -> PathBuf {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, vec![b'x'; 5000]).unwrap();
        p
    }

    /// Stamp `p` as written a day before the pass.
    fn recent(&self, p: &Path) {
        touch(p, self.now - DAY);
    }

    fn cleaner<'a>(&self, probe: &'a dyn Fn() -> anyhow::Result<OpenFiles>) -> TempFolders<'a> {
        TempFolders {
            roots: vec![self.root.clone()],
            min_age: 7 * DAY,
            repo_age: Some(30 * DAY),
            keep: vec![],
            probe,
            plan_for: Duration::from_secs(60),
            apply_for: Duration::from_secs(60),
        }
    }

    fn run(&self, c: &TempFolders<'_>, mode: CleanupMode, snap: &Snapshot) -> Vec<Decision> {
        let fresh = || snap.clone();
        let cx = Pass {
            now: self.now,
            dry_run: false,
            tier: Tier::Normal,
            snapshot: snap,
            fresh: &fresh,
        };
        registry::run(c, &cx, mode)
    }

    /// Delete for real, with the real list of this process's open files and nothing else running.
    fn clean(&self) -> Vec<Decision> {
        self.run(&self.cleaner(&mine), CleanupMode::On, &quiet())
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(&self.root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// The entry moved aside, while a pass holds one there.
    fn aside(&self, name: &str) -> Option<PathBuf> {
        let q = self.names().into_iter().find(|n| n.starts_with(ASIDE))?;
        let p = self.root.join(q).join(name);
        p.symlink_metadata().is_ok().then_some(p)
    }
}

/// What this test's own process holds open.
fn mine() -> anyhow::Result<OpenFiles> {
    open_files::of(&[std::process::id()])
}

fn touch(p: &Path, at: SystemTime) {
    filetime::set_file_mtime(p, filetime::FileTime::from_system_time(at)).unwrap();
}

fn quiet() -> Snapshot {
    Snapshot {
        processes: Some(vec![]),
        commands: Some(vec!["/sbin/launchd".into()]),
        sessions: Some(vec![]),
        transcripts: Some(vec![]),
    }
}

/// What was done with `name`, and the first reason.
fn of<'a>(ds: &'a [Decision], name: &str) -> (Action, &'a str) {
    let d = ds
        .iter()
        .find(|d| Path::new(&d.target).file_name().is_some_and(|n| n == name))
        .unwrap_or_else(|| panic!("no decision for {name}: {ds:?}"));
    (d.action, d.why.first().map_or("", String::as_str))
}

/// `action` was done with `name`; if not, the failure says why.
#[track_caller]
fn did(ds: &[Decision], name: &str, action: Action) {
    let (got, why) = of(ds, name);
    assert_eq!(got, action, "{name}: {why:?} in {ds:?}");
}

#[track_caller]
fn kept(ds: &[Decision], name: &str, why: &str) {
    let (action, got) = of(ds, name);
    assert_eq!(action, Action::Kept, "{name}: {got} in {ds:?}");
    assert!(got.contains(why), "{name}: {got:?} should say {why:?}");
}

#[test]
fn old_files_and_folders_go_and_the_rest_stays() {
    let f = Fix::new();
    f.file("raw123/a/b.txt");
    f.file("notes.txt");
    let new = f.file("fresh.txt");
    f.recent(&new);
    let ds = f.clean();
    did(&ds, "raw123", Action::Removed);
    did(&ds, "notes.txt", Action::Removed);
    kept(&ds, "fresh.txt", "changed in the last 7");
    assert_eq!(f.names(), ["fresh.txt"], "and no folder of its own is left");
    assert!(ds
        .iter()
        .all(|d| d.action != Action::Removed || d.bytes >= Some(4096)));
}

#[test]
fn report_mode_only_says_what_would_go() {
    let f = Fix::new();
    f.file("raw123/a.txt");
    let c = f.cleaner(&mine);
    let ds = f.run(&c, CleanupMode::Report, &quiet());
    did(&ds, "raw123", Action::WouldRemove);
    assert!(ds[0].bytes >= Some(4096));
    assert_eq!(f.names(), ["raw123"]);
    assert!(f.run(&c, CleanupMode::Off, &quiet()).is_empty());
}

#[test]
fn something_recent_deep_inside_keeps_the_whole_entry() {
    let f = Fix::new();
    f.recent(&f.file("written/a/b/c/d/e/f/g/h/i.txt"));
    f.file("written/old.txt");
    // Not written, but read since: someone still uses it.
    let read = f.file("read/a.txt");
    filetime::set_file_atime(&read, filetime::FileTime::from_system_time(f.now - DAY)).unwrap();
    // A clock that ran ahead says nothing about age.
    touch(&f.file("ahead/a.txt"), f.now + 30 * DAY);
    let ds = f.clean();
    for n in ["written", "read", "ahead"] {
        kept(&ds, n, "changed in the last 7");
    }
    assert!(f.root.join("written/old.txt").exists());
}

#[test]
fn an_open_file_or_a_working_folder_keeps_its_entry() {
    let f = Fix::new();
    let held = fs::File::open(f.file("open/deep/a.log")).unwrap();
    f.file("worked-in/sub/a.txt");
    f.file("free/a.txt");
    // Open through another name of the same file.
    let linked = f.file("linked.txt");
    let other = f.outside.join("other");
    fs::hard_link(&linked, &other).unwrap();
    let held2 = fs::File::open(&other).unwrap();
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .current_dir(f.root.join("worked-in/sub"))
        .spawn()
        .unwrap();
    let probe = || open_files::of(&[std::process::id(), child.id()]);
    let ds = f.run(&f.cleaner(&probe), CleanupMode::On, &quiet());
    child.kill().unwrap();
    child.wait().unwrap();
    for n in ["open", "worked-in", "linked.txt"] {
        kept(&ds, n, "process");
    }
    did(&ds, "free", Action::Removed);
    drop((held, held2));
    let ds = f.clean();
    assert!(ds.iter().all(|d| d.action == Action::Removed), "{ds:?}");
    assert!(other.exists());
}

#[test]
fn a_name_on_a_command_line_keeps_its_entry_however_it_is_written() {
    let f = Fix::new();
    for n in ["one-dir", "two-dir", "three-dir", "free-dir"] {
        f.file(&format!("{n}/a.txt"));
    }
    let snap = Snapshot {
        commands: Some(vec![
            format!("java -Dtmp={}//one-dir/x", f.root.display()),
            "python3 two-dir/a.txt".into(),
            "sh -c 'cd /elsewhere/link/THREE-DIR; run'".into(),
        ]),
        ..quiet()
    };
    let ds = f.run(&f.cleaner(&mine), CleanupMode::On, &snap);
    for n in ["one-dir", "two-dir", "three-dir"] {
        kept(&ds, n, "process names it");
    }
    assert_eq!(f.names(), ["one-dir", "three-dir", "two-dir"]);
}

#[test]
fn a_name_the_process_list_cannot_show_stays() {
    let f = Fix::new();
    f.file("caf\u{e9}/a.txt");
    f.file("two\nlines");
    let ds = f.clean();
    kept(&ds, "caf\u{e9}", "name");
    kept(&ds, "two\nlines", "name");
}

#[test]
fn sessions_and_transcripts_keep_their_folders() {
    let f = Fix::new();
    for n in ["s-cwd", "t-cwd", "t-project", "free"] {
        f.file(&format!("{n}/a.txt"));
    }
    // A session listed through a link to the folder.
    let link = f.outside.join("link");
    symlink(&f.root, &link).unwrap();
    let hit = |project: &str, cwds: Option<Vec<PathBuf>>| TranscriptHit {
        session_id: "s".into(),
        project_dir: project.into(),
        cwds,
        written: f.now,
    };
    let project =
        crate::fleet::agent::cleanup::live::project_dir_name(&f.root.join("t-project/sub"));
    let mut snap = Snapshot {
        sessions: Some(vec![SessionInfo {
            cwd: link.join("s-cwd").to_string_lossy().into_owned(),
            ..SessionInfo::default()
        }]),
        transcripts: Some(vec![
            hit("-x", Some(vec![f.root.join("t-cwd/a")])),
            hit(&project, Some(vec![])),
        ]),
        ..quiet()
    };
    let c = f.cleaner(&mine);
    let ds = f.run(&c, CleanupMode::On, &snap);
    for n in ["s-cwd", "t-cwd", "t-project"] {
        kept(&ds, n, "session");
    }
    did(&ds, "free", Action::Removed);
    // A transcript nobody can read may name anything.
    snap.transcripts = Some(vec![hit("-x", None)]);
    snap.sessions = Some(vec![]);
    let ds = f.run(&c, CleanupMode::On, &snap);
    assert!(ds.iter().all(|d| d.action == Action::Kept), "{ds:?}");
}

#[test]
fn anything_unknown_keeps_everything() {
    let f = Fix::new();
    f.file("entry/a.txt");
    let c = f.cleaner(&mine);
    for snap in [
        Snapshot {
            processes: None,
            ..quiet()
        },
        Snapshot {
            commands: None,
            ..quiet()
        },
        Snapshot {
            sessions: None,
            ..quiet()
        },
        Snapshot {
            transcripts: None,
            ..quiet()
        },
    ] {
        kept(&f.run(&c, CleanupMode::On, &snap), "entry", "unknown");
    }
    let failed = || anyhow::bail!("no lsof");
    kept(
        &f.run(&f.cleaner(&failed), CleanupMode::On, &quiet()),
        "entry",
        "unknown",
    );
    // A listing that misses the handle this very process holds may miss anything.
    let blind = || Ok(OpenFiles::default());
    kept(
        &f.run(&f.cleaner(&blind), CleanupMode::On, &quiet()),
        "entry",
        "unknown",
    );
    // It worked for the plan, and fails before or after the move: back it goes.
    for good in [1, 2] {
        let n = Cell::new(0);
        let probe = || {
            n.set(n.get() + 1);
            if n.get() > good {
                anyhow::bail!("gone");
            }
            mine()
        };
        let ds = f.run(&f.cleaner(&probe), CleanupMode::On, &quiet());
        assert_eq!(n.get(), good + 1);
        kept(&ds, "entry", "unknown");
        assert_eq!(f.names(), ["entry"]);
        assert!(f.root.join("entry/a.txt").exists());
    }
}

#[test]
fn sockets_pipes_locks_and_checkouts_are_never_touched() {
    use std::os::unix::net::UnixListener;
    let f = Fix::new();
    let cases: &[(&str, &str)] = &[
        ("a.lock", "lock file"),
        ("daemon.pid", "lock file"),
        ("compiler-client-12-is-running", "lock file"),
        ("inner-lock/x/build.lock", "lock file"),
        ("image/disk.dmg", "disk image"),
        ("checkout/.git/HEAD", "git"),
        ("bare/objects/x", "git"),
        (".hidden", "hidden"),
    ];
    for (rel, _) in cases {
        f.file(rel);
    }
    f.file("bare/HEAD");
    f.file("bare/refs/x");
    f.file("manifest/Cargo.lock");
    fs::create_dir(f.root.join("inner-sock")).unwrap();
    for to in ["sock", "inner-sock/s"] {
        drop(UnixListener::bind(f.root.join(to)).unwrap());
    }
    fs::create_dir(f.root.join("inner-fifo")).unwrap();
    for p in ["fifo", "inner-fifo/p"] {
        assert!(std::process::Command::new("mkfifo")
            .arg(f.root.join(p))
            .status()
            .unwrap()
            .success());
    }
    let before = f.names().len();
    let ds = f.clean();
    for (rel, why) in cases {
        kept(&ds, rel.split('/').next().unwrap(), why);
    }
    for n in ["sock", "inner-sock", "fifo", "inner-fifo"] {
        kept(&ds, n, "socket, pipe or device");
    }
    // Not that kind of lock.
    did(&ds, "manifest", Action::Removed);
    assert_eq!(f.names().len(), before - 1);
}

#[test]
fn names_of_running_services_stay() {
    let f = Fix::new();
    let always = [
        "pooltime-x",
        "claude-501",
        "Claude",
        "cc-daemon-501",
        "ssh-AbC",
        "tmux-501",
        "com.apple.launchd.x",
        "android-me",
        "hsperfdata_me",
        "CoreSimulator",
        "systemd-private-x",
    ];
    let gradle = ["gradle-worker-1", "kotlin-daemon.2026.log"];
    for n in always.iter().chain(&gradle) {
        f.file(&format!("{n}/a.txt"));
    }
    let snap = Snapshot {
        commands: Some(vec![
            "java org.gradle.launcher.daemon.bootstrap.GradleDaemon".into(),
        ]),
        ..quiet()
    };
    let c = f.cleaner(&mine);
    let ds = f.run(&c, CleanupMode::On, &snap);
    for n in always.iter().chain(&gradle) {
        kept(&ds, n, "service");
    }
    let ds = f.clean();
    for n in always {
        kept(&ds, n, "service");
    }
    for n in gradle {
        // No daemon runs.
        did(&ds, n, Action::Removed);
    }
}

#[test]
fn links_are_never_followed() {
    let f = Fix::new();
    let secret = f.outside.join("keep.txt");
    fs::write(&secret, "x").unwrap();
    f.file("dir/a.txt");
    symlink(&f.outside, f.root.join("dir/out")).unwrap();
    symlink(&secret, f.root.join("dir/file")).unwrap();
    symlink(&f.outside, f.root.join("top-link")).unwrap();
    let ds = f.clean();
    did(&ds, "dir", Action::Removed);
    kept(&ds, "top-link", "link");
    assert_eq!(fs::read(&secret).unwrap(), b"x");
    // A root that is itself a link is not cleaned.
    let link = f.outside.join("root-link");
    symlink(&f.root, &link).unwrap();
    f.file("again/a.txt");
    let mut c = f.cleaner(&mine);
    c.roots = vec![link];
    let ds = f.run(&c, CleanupMode::On, &quiet());
    assert!(ds.iter().all(|d| d.action == Action::Kept), "{ds:?}");
    assert!(f.root.join("again/a.txt").exists());
}

#[test]
fn a_folder_it_could_only_partly_delete_stays_whole() {
    let f = Fix::new();
    for (n, mode) in [("read-only", 0o555), ("unreadable", 0o000)] {
        f.file(&format!("{n}/sub/a.txt"));
        f.file(&format!("{n}/b.txt"));
        fs::set_permissions(f.root.join(n).join("sub"), fs::Permissions::from_mode(mode)).unwrap();
    }
    let ds = f.clean();
    for n in ["read-only", "unreadable"] {
        kept(&ds, n, "can't change");
        assert!(f.root.join(n).join("b.txt").exists());
        fs::set_permissions(
            f.root.join(n).join("sub"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
}

#[test]
fn folders_pooltime_uses_and_other_roots_stay() {
    let f = Fix::new();
    f.file("tmp-user/a.txt");
    f.file("home-dir/me/a.txt");
    f.file("free/a.txt");
    let mut c = f.cleaner(&mine);
    c.roots.push(f.root.join("tmp-user"));
    c.keep = vec![f.root.join("home-dir/me"), f.outside.clone()];
    let ds = f.run(&c, CleanupMode::On, &quiet());
    kept(&ds, "tmp-user", "pooltime uses");
    kept(&ds, "home-dir", "pooltime uses");
    did(&ds, "free", Action::Removed);
    // Inside the second root.
    did(&ds, "a.txt", Action::Removed);
}

/// Runs `hook` just before the last look at the open files, when the entries are moved aside.
fn after_the_move<'a>(hook: impl Fn() + 'a) -> impl Fn() -> anyhow::Result<OpenFiles> + 'a {
    let n = Cell::new(0);
    move || {
        n.set(n.get() + 1);
        if n.get() == 3 {
            hook();
        }
        mine()
    }
}

#[test]
fn use_that_starts_between_the_check_and_the_removal_brings_it_back() {
    let f = Fix::new();
    f.file("opened/a.txt");
    f.file("written/a.txt");
    f.file("quiet/a.txt");
    let held = Cell::new(None);
    let probe = after_the_move(|| {
        held.set(fs::File::open(f.aside("opened").unwrap().join("a.txt")).ok());
        f.recent(&f.aside("written").unwrap().join("a.txt"));
    });
    let ds = f.run(&f.cleaner(&probe), CleanupMode::On, &quiet());
    kept(&ds, "opened", "process");
    kept(&ds, "written", "changed");
    did(&ds, "quiet", Action::Removed);
    assert_eq!(f.names(), ["opened", "written"]);
    assert!(f.root.join("opened/a.txt").exists());
    assert!(held.take().is_some());
}

#[test]
fn an_entry_made_anew_under_the_same_name_is_untouched() {
    let f = Fix::new();
    f.file("name/old.txt");
    f.file("back/old.txt");
    let held = Cell::new(None);
    let probe = after_the_move(|| {
        f.file("name/new.txt");
        // This one is in use, and its name is taken when it should go back.
        held.set(fs::File::open(f.aside("back").unwrap().join("old.txt")).ok());
        f.file("back/new.txt");
    });
    let ds = f.run(&f.cleaner(&probe), CleanupMode::On, &quiet());
    did(&ds, "name", Action::Removed);
    assert!(f.root.join("name/new.txt").exists());
    did(&ds, "back", Action::Failed);
    assert!(f.root.join("back/new.txt").exists());
    assert!(
        f.aside("back").unwrap().join("old.txt").exists(),
        "nothing is lost"
    );
}

#[test]
fn an_entry_swapped_after_the_plan_is_judged_as_it_is_now() {
    let f = Fix::new();
    f.file("swapped/a.txt");
    f.file("linked/a.txt");
    let precious = f.outside.join("precious.txt");
    fs::write(&precious, "x").unwrap();
    let n = Cell::new(0);
    let probe = || {
        n.set(n.get() + 1);
        if n.get() == 2 {
            fs::remove_dir_all(f.root.join("swapped")).unwrap();
            f.recent(&f.file("swapped/new.txt"));
            fs::remove_dir_all(f.root.join("linked")).unwrap();
            symlink(&f.outside, f.root.join("linked")).unwrap();
        }
        mine()
    };
    let ds = f.run(&f.cleaner(&probe), CleanupMode::On, &quiet());
    kept(&ds, "swapped", "changed");
    kept(&ds, "linked", "link");
    assert!(f.root.join("swapped/new.txt").exists());
    assert!(precious.exists());
}

#[test]
fn what_an_interrupted_pass_left_aside_is_put_back() {
    let f = Fix::new();
    // The agent restarts itself onto an update under the same process id.
    let left = format!("{ASIDE}{}-1", std::process::id());
    f.recent(&f.file(&format!("{left}/entry/a.txt")));
    f.file(&format!("{left}/taken/old.txt"));
    f.recent(&f.file("taken/new.txt"));
    // Another pass that runs now holds its folder locked.
    let running = f.file(&format!("{ASIDE}1-1/theirs/a.txt"));
    let folder = fs::File::open(running.ancestors().nth(2).unwrap()).unwrap();
    rustix::fs::flock(&folder, FlockOperation::LockExclusive).unwrap();
    f.clean();
    assert!(f.root.join("entry/a.txt").exists());
    assert!(running.exists());
    // Old, and in no one's way: still never deleted, since its own name says nothing about
    // what is in it.
    let ds = f.clean();
    kept(&ds, &left, "set aside by a cleanup");
    assert!(f.root.join(&left).join("taken/old.txt").exists());
}

#[test]
fn out_of_time_means_kept() {
    let f = Fix::new();
    f.file("entry/a.txt");
    let mut c = f.cleaner(&mine);
    c.plan_for = Duration::ZERO;
    kept(
        &f.run(&c, CleanupMode::On, &quiet()),
        "entry",
        "out of time",
    );
    let mut c = f.cleaner(&mine);
    c.apply_for = Duration::ZERO;
    kept(
        &f.run(&c, CleanupMode::On, &quiet()),
        "entry",
        "out of time",
    );
    assert_eq!(f.names(), ["entry"]);
}

#[test]
fn mounts_are_read_with_their_escapes() {
    let text =
        "36 35 98:0 / /tmp/a\\040b rw - ext4 /dev/x rw\n37 35 0:5 /x /tmp/c rw - tmpfs t rw\n";
    assert_eq!(
        mount_points(text),
        [PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")]
    );
}

#[test]
fn a_mount_point_keeps_its_entry() {
    let f = Fix::new();
    f.file("holds/mnt/a.txt");
    let mounts = [f.root.join("holds/mnt")];
    let why = in_mounts(&mounts, &f.root, std::ffi::OsStr::new("holds"));
    assert!(why);
    assert!(!in_mounts(&mounts, &f.root, std::ffi::OsStr::new("hold")));
}

#[test]
fn the_folders_are_the_systems_own_and_none_for_root() {
    assert!(system_roots(0).is_empty());
    let roots = system_roots(crate::fsutil::uid());
    assert!(!roots.is_empty());
    for r in &roots {
        assert_eq!(&r.canonicalize().unwrap(), r, "resolved");
        assert!(["/private/tmp", "/private/var/folders", "/tmp"]
            .iter()
            .any(|p| r.starts_with(p)));
    }
}

#[test]
fn removals_are_logged_as_one_line_per_folder_and_reason() {
    let d = |target: &str, action, why: &str| Decision {
        at: 1,
        cleaner: ID.into(),
        target: target.into(),
        bytes: Some(10),
        count: None,
        action,
        why: vec![why.into()],
    };
    let ds = collapse(vec![
        d("/t/a", Action::Removed, "old"),
        d("/t/b", Action::Removed, "old"),
        d("/u/c", Action::Removed, "old"),
        d("/t/d", Action::Failed, "busy"),
        d("/t/e", Action::Kept, "recent"),
        d("/t/f", Action::WouldRemove, "old"),
    ]);
    let got: Vec<_> = ds
        .iter()
        .map(|d| (d.target.as_str(), d.action, d.count, d.bytes))
        .collect();
    assert_eq!(
        got,
        [
            ("/t/e", Action::Kept, None, Some(10)),
            ("/t/f", Action::WouldRemove, None, Some(10)),
            ("/t", Action::Removed, Some(2), Some(20)),
            ("/u", Action::Removed, Some(1), Some(10)),
            ("/t", Action::Failed, Some(1), Some(10)),
        ]
    );
}

/// A whole pass over a folder of our own, as the agent runs it.
#[test]
fn a_pass_reports_by_default_and_deletes_only_when_told_to() {
    use crate::fleet::agent::cleanup::{describe, run_pass_with, Extras, Live, PassReport};
    struct Quiet;
    impl Live for Quiet {
        fn cwds(&self) -> Option<Vec<PathBuf>> {
            Some(vec![])
        }
        fn commands(&self) -> Option<Vec<String>> {
            Some(vec![])
        }
        fn snapshot(&self) -> Snapshot {
            quiet()
        }
    }
    let f = Fix::new();
    f.file("raw1/a.txt");
    f.file("raw2/a.txt");
    f.file(".hidden");
    let pass = |mode, dry_run| -> PassReport {
        let policy = crate::fleet::agent::config::CleanupConfig {
            builtin_caches: false,
            ..Default::default()
        };
        let extras = Extras {
            temp: Some(Setup {
                mode,
                roots: vec![f.root.clone()],
                min_age: 7 * DAY,
                repo_age: None,
                keep: vec![],
            }),
            ..Extras::default()
        };
        run_pass_with(
            &Default::default(),
            &policy,
            Some(&[]),
            &Default::default(),
            dry_run,
            f.now,
            None,
            &Quiet,
            &extras,
        )
    };
    let r = pass(CleanupMode::Report, false);
    assert!(r.removed.is_empty() && r.errors.is_empty());
    assert_eq!(f.names().len(), 3);
    let text = describe(&r, false).join("\n");
    assert!(text.contains("would remove 2"), "{text}");
    assert!(text.contains("hidden: 1"), "{text}");
    assert!(!text.contains("raw1"), "thousands of names: {text}");
    // A dry run is someone reading the list.
    let text = describe(&pass(CleanupMode::On, true), true).join("\n");
    assert!(text.contains("raw1") && text.contains("raw2"), "{text}");
    assert_eq!(f.names().len(), 3);
    let r = pass(CleanupMode::On, false);
    assert_eq!(f.names(), [".hidden"], "{:?}", describe(&r, true));
    assert_eq!(r.removed.len(), 1, "one line for all of them");
    assert!(r.removed[0].bytes >= 8192);
    assert!(describe(&r, false).join("\n").contains("removed 2"));
}

/// macOS marks its services' own folders in `$TMPDIR` so (`sunlnk`), running or not.
#[test]
fn what_the_system_marked_stays() {
    const SF_NOUNLINK: u32 = 0x0010_0000;
    const SF_RESTRICTED: u32 = 0x0008_0000;
    const UF_IMMUTABLE: u32 = 0x2;
    const UF_HIDDEN: u32 = 0x8000;
    for f in [SF_NOUNLINK, SF_RESTRICTED, UF_IMMUTABLE] {
        assert!(marked(f) && marked(f | UF_HIDDEN), "{f:x}");
    }
    assert!(!marked(0) && !marked(UF_HIDDEN));
}

#[cfg(target_os = "macos")]
#[test]
fn an_immutable_file_inside_keeps_the_entry_whole() {
    let f = Fix::new();
    let p = f.file("flagged/sub/a.txt");
    f.file("flagged/b.txt");
    let chflags = |flag: &str| {
        let ok = std::process::Command::new("chflags")
            .arg(flag)
            .arg(&p)
            .status();
        assert!(ok.unwrap().success());
    };
    chflags("uchg");
    let ds = f.clean();
    chflags("nouchg");
    kept(&ds, "flagged", "can't change");
    assert!(f.root.join("flagged/b.txt").exists());
}

#[test]
fn the_rust_tempfile_crates_names_are_not_hidden_things() {
    let f = Fix::new();
    for n in [".tmpAb12Cd", ".tmpfile", ".tmp-Ab12C", ".tmpAb12Cde"] {
        f.file(&format!("{n}/a.txt"));
    }
    let ds = f.clean();
    did(&ds, ".tmpAb12Cd", Action::Removed);
    for n in [".tmpfile", ".tmp-Ab12C", ".tmpAb12Cde"] {
        kept(&ds, n, "hidden");
    }
}

#[test]
fn a_changed_status_alone_keeps_an_entry() {
    let f = Fix::new();
    let p = f.file("moved-in.txt");
    let old = filetime::FileTime::from_system_time(SystemTime::now() - 30 * DAY);
    filetime::set_file_times(&p, old, old).unwrap();
    let now = Fix {
        now: SystemTime::now(),
        ..f
    };
    kept(&now.clean(), "moved-in.txt", "changed in the last 7");
}

fn root_of(f: &Fix) -> Root {
    Root::open(&f.root).unwrap()
}

#[test]
fn entries_set_aside_go_back_when_the_pass_dies() {
    let f = Fix::new();
    f.file("entry/a.txt");
    let root = root_of(&f);
    let id = id(&lstat(root.fd.as_fd(), c"entry").unwrap());
    let mut aside = Aside::new(&root, crate::fsutil::uid()).unwrap();
    aside.take(c"entry", id).unwrap();
    assert!(!f.root.join("entry").exists());
    // Held: a recovery meanwhile leaves it alone.
    recover(&root, crate::fsutil::uid(), true);
    assert!(!f.root.join("entry").exists());
    drop(aside);
    assert_eq!(f.names(), ["entry"]);
}

#[test]
fn an_entry_swapped_just_before_the_move_goes_back() {
    let f = Fix::new();
    f.file("entry/a.txt");
    let root = root_of(&f);
    let mut aside = Aside::new(&root, crate::fsutil::uid()).unwrap();
    let got = aside.take(c"entry", (root.id.0, 1));
    assert_eq!(got, Err(Outcome::Kept(vec!["it changed meanwhile".into()])));
    drop(aside);
    assert_eq!(f.names(), ["entry"]);
}

#[test]
fn a_folder_swapped_for_a_link_or_another_is_not_opened() {
    let f = Fix::new();
    fs::create_dir(f.root.join("real")).unwrap();
    fs::create_dir(f.root.join("other")).unwrap();
    symlink(f.root.join("real"), f.root.join("link")).unwrap();
    let root = root_of(&f);
    let dir = root.fd.as_fd();
    let real = lstat(dir, c"real").unwrap();
    assert!(open_folder(dir, c"real", &real).is_ok());
    assert!(open_folder(dir, c"link", &real).is_err());
    assert!(open_folder(dir, c"other", &real).is_err());
}

#[test]
fn another_users_files_and_other_devices_stay() {
    let f = Fix::new();
    f.file("entry/a.txt");
    let root = root_of(&f);
    let open = OpenFiles::default();
    let look = |uid, dev| Look {
        now: f.now,
        min_age: 7 * DAY,
        repo_age: None,
        uid,
        dev,
        open: &open,
        deadline: Instant::now() + DAY,
        moved: false,
    };
    let uid = crate::fsutil::uid();
    let see = |uid, dev| look(uid, dev).entry(root.fd.as_fd(), c"entry");
    assert_eq!(see(uid, root.id.0).unwrap().size.nodes, 2);
    assert!(see(uid + 1, root.id.0)
        .unwrap_err()
        .contains("another user"));
    assert!(see(uid, root.id.0 + 1).unwrap_err().contains("mount"));
    assert!(delete(root.fd.as_fd(), c"entry", root.id.0 + 1, &mut false).is_err());
    assert!(f.root.join("entry/a.txt").exists());
}

#[test]
fn a_mount_inside_keeps_the_entry_and_the_system_lists_them() {
    let f = Fix::new();
    let mut open = OpenFiles::default();
    let root = root_of(&f);
    open.ids.insert(root.id);
    let mut used = InUse::new(&f.root, root.id, &[], &quiet(), Ok(open));
    assert_eq!(used.unknown, None);
    assert!(
        used.mounts.contains(&PathBuf::from("/")),
        "{:?}",
        used.mounts
    );
    assert_eq!(used.why(&f.root, OsStr::new("holds-it")), None);
    used.mounts.push(f.root.join("holds-it/mnt"));
    let why = used.why(&f.root, OsStr::new("holds-it")).unwrap();
    assert!(why.contains("mount"), "{why}");
}

#[test]
fn folders_nested_without_end_stay() {
    let f = Fix::new();
    f.file(&format!("deep/{}a.txt", "d/".repeat(MAX_DEPTH + 1)));
    kept(&f.clean(), "deep", "too deep");
}

#[test]
fn setup_follows_the_machine_and_its_settings() {
    use crate::fleet::proto::MachineLocation::{Local, Remote};
    let home = Path::new("/home/user");
    let state = Path::new("/home/user/.pooltime/fleet");
    let mut cfg = AgentConfig::new(
        "https://fleet.example".into(),
        "t".into(),
        "m".into(),
        "c".into(),
    );
    cfg.repos.insert("app".into(), "/tmp/app".into());
    let setup = |cfg: &AgentConfig| super::setup(cfg, Some(home), vec!["/tmp/p".into()], state);
    for at in [None, Some(Local), Some(Remote)] {
        cfg.location = at;
        let s = setup(&cfg).unwrap();
        assert_eq!(s.mode, CleanupMode::On);
        assert_eq!((s.min_age, s.repo_age), (7 * DAY, Some(30 * DAY)));
    }
    cfg.cleanup.temp_folders = CleanupMode::Off;
    assert_eq!(setup(&cfg), None);
    cfg.cleanup.temp_folders = CleanupMode::Report;
    cfg.cleanup.temp_repo_days = 3;
    assert_eq!(
        setup(&cfg).unwrap().repo_age,
        Some(7 * DAY),
        "not before the rest"
    );
    cfg.cleanup.temp_repo_days = 0;
    cfg.cleanup.temp_days = 0;
    let s = setup(&cfg).unwrap();
    assert_eq!(s.mode, CleanupMode::Report);
    assert_eq!(s.repo_age, None, "0 keeps them");
    assert_eq!(s.min_age, DAY, "never less than a day");
    for p in ["/tmp/p", "/tmp/app", "/home/user", "/home/user/.pooltime"] {
        assert!(s.keep.contains(&PathBuf::from(p)), "{p}: {:?}", s.keep);
    }
}

#[test]
fn folders_mounted_into_a_container_are_found_by_their_source() {
    let own = "30 1 8:1 / / rw - ext4 /dev/a rw\n31 30 0:40 / /tmp rw - tmpfs t rw\n";
    let container = "90 80 0:50 / / rw - overlay o rw\n\
        91 90 0:40 /site /data rw - tmpfs t rw\n\
        92 90 0:40 /two\\040w/in /more rw - tmpfs t rw\n\
        93 90 8:1 /srv/other /other rw - ext4 /dev/a rw\n";
    let tmp = Path::new("/tmp");
    assert_eq!(
        mounted_elsewhere(own, container, tmp),
        Some(vec!["/tmp/site".into(), "/tmp/two w/in".into()])
    );
    assert_eq!(
        mounted_elsewhere(own, own, tmp),
        Some(vec![]),
        "/tmp itself"
    );
    // /tmp as a plain folder of the root volume.
    let plain = "30 1 8:1 /@ / rw - btrfs /dev/a rw\n";
    let container = "91 90 8:1 /@/tmp/site /data rw - btrfs /dev/a rw\n";
    assert_eq!(
        mounted_elsewhere(plain, container, tmp),
        Some(vec!["/tmp/site".into()])
    );
    assert_eq!(mounted_elsewhere("", container, tmp), None);
}

#[test]
fn what_is_left_of_a_deletion_is_never_put_back() {
    let f = Fix::new();
    let left = format!("{ASIDE}1-1");
    let part = f.file(&format!("{left}/{DOOMED}77/half.txt"));
    f.file(&format!("{left}/entry/a.txt"));
    let c = f.cleaner(&mine);
    recover_left_in(&c.roots);
    assert_eq!(
        f.names(),
        [left.as_str(), "entry"],
        "only the whole one goes back"
    );
    assert!(part.exists(), "nothing is deleted without the setting");
    f.run(&c, CleanupMode::Report, &quiet());
    assert!(part.exists());
    f.recent(&f.root.join("entry/a.txt"));
    f.clean();
    assert_eq!(f.names(), ["entry"]);
}

/// Forbid deleting `p`, in a way its flags and mode don't show.
#[cfg(target_os = "macos")]
fn forbid(p: &Path) {
    for (acl, p) in [
        ("everyone deny delete", p),
        ("everyone deny delete_child", p.parent().unwrap()),
    ] {
        let ok = std::process::Command::new("chmod")
            .args(["+a", acl])
            .arg(p)
            .status();
        assert!(ok.unwrap().success());
    }
}

#[cfg(target_os = "macos")]
fn allow(root: &Path) {
    let ok = std::process::Command::new("chmod")
        .args(["-R", "-N"])
        .arg(root)
        .status();
    assert!(ok.unwrap().success());
}

#[cfg(target_os = "macos")]
#[test]
fn an_entry_nothing_of_could_be_deleted_goes_back_whole() {
    let f = Fix::new();
    let held = f.file("entry/sub/b.txt");
    forbid(&held);
    let ds = f.clean();
    let left = f.names();
    allow(&f.root);
    assert_eq!(ds[0].action, Action::Failed, "{ds:?}");
    let why = ds[0].why.join(", ");
    assert!(!why.contains("what is left"), "{why}");
    assert_eq!(left, ["entry"]);
    assert!(held.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn a_deletion_refused_midway_is_reported_and_not_passed_off_as_whole() {
    let f = Fix::new();
    for i in 1..12 {
        f.file(&format!("entry/sub/{i}/a.txt"));
    }
    // One of a dozen folders refuses; most orders delete something first.
    let held = f.root.join("entry/sub/7/a.txt");
    forbid(&held);
    let ds = f.clean();
    let left = f.names();
    let whole = (1..12).all(|i| f.root.join(format!("entry/sub/{i}/a.txt")).exists());
    allow(&f.root);
    assert_eq!(ds[0].action, Action::Failed, "{ds:?}");
    let why = ds[0].why.join(", ");
    if left.contains(&"entry".to_owned()) {
        assert!(whole, "back under its name only when nothing is missing");
    } else {
        assert!(why.contains("what is left of it is in"), "{why}");
    }
}

#[test]
fn a_mount_only_a_sandbox_sees_counts() {
    let own = "30 1 8:1 / / rw - ext4 /dev/a rw\n";
    let sandbox = "90 80 0:50 / / rw - overlay o rw\n91 90 0:77 / /tmp/foo rw - tmpfs t rw\n";
    let seen = mounts_seen(own, [&sandbox.to_owned()], Path::new("/tmp")).unwrap();
    assert!(in_mounts(&seen, Path::new("/tmp"), OsStr::new("foo")));
    assert!(!in_mounts(&seen, Path::new("/tmp"), OsStr::new("bar")));
}

/// It has no mounts to read any more, and doesn't say yet that it ended (#487).
#[test]
fn a_process_that_is_just_ending_does_not_make_the_mounts_unknown() {
    let proc = open_files::tests::proc_with_one_ending(1);
    let seen = mounts_in(proc.path(), Path::new("/tmp"), open_files::ENDING).unwrap();
    assert_eq!(seen, [Path::new("/")]);
    // One that still runs when the time is up may have any.
    let proc = open_files::tests::proc_with_one_ending(1);
    let e = mounts_in(proc.path(), Path::new("/tmp"), Duration::ZERO).unwrap_err();
    assert!(format!("{e:#}").contains("12/mountinfo"), "{e:#}");
}

#[test]
fn only_a_process_that_ended_may_have_no_mounts() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("12");
    assert_eq!(mountinfo(&dir).unwrap(), None, "gone");
    fs::create_dir(&dir).unwrap();
    let status = |state: &str| {
        let text = format!("Name:\tState: Z\nState:\t{state}\nPPid:\t7\n");
        fs::write(dir.join("status"), text).unwrap();
    };
    for state in ["Z (zombie)", "X (dead)"] {
        status(state);
        assert_eq!(mountinfo(&dir).unwrap(), None, "{state}");
    }
    // Ending, or one that can't be read: it looks the same, and may have any.
    for state in ["R (running)", "S (sleeping)", "D (disk sleep)"] {
        status(state);
        assert!(mountinfo(&dir).is_err(), "{state}");
    }
    // Its state can't be read either, which doesn't mean that it ended.
    fs::remove_file(dir.join("status")).unwrap();
    fs::create_dir(dir.join("status")).unwrap();
    assert!(mountinfo(&dir).is_err());
    fs::write(dir.join("mountinfo"), "30 1 8:1 / / rw\n").unwrap();
    assert_eq!(mountinfo(&dir).unwrap().unwrap(), "30 1 8:1 / / rw\n");
}

fn git(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=user@example.com"])
        // It tidies up on its own in the background otherwise.
        .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(ok.status.success(), "{args:?}: {ok:?}");
}

/// Repositories git made: `name/repo`, with one commit.
fn repo(f: &Fix, name: &str) -> PathBuf {
    let dir = f
        .file(&format!("{name}/repo/a.txt"))
        .parent()
        .unwrap()
        .to_path_buf();
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "one"]);
    dir
}

#[test]
fn a_repository_with_no_remote_goes_after_its_own_longer_wait() {
    let mut f = Fix::new();
    let start = SystemTime::now();
    repo(&f, "plain-repo");
    fs::create_dir(f.root.join("bare-repo")).unwrap();
    git(&f.root.join("bare-repo"), &["init", "-q", "--bare"]);
    let ds = f.clean();
    for n in ["plain-repo", "bare-repo"] {
        kept(&ds, n, "git repository changed in the last 30 days");
    }
    // Kept for good when so set.
    f.now = start + 40 * DAY;
    let mut c = f.cleaner(&mine);
    c.repo_age = None;
    let ds = f.run(&c, CleanupMode::On, &quiet());
    kept(&ds, "plain-repo", "git");
    // Looking at them is not using them.
    for _ in 0..2 {
        let c = f.cleaner(&mine);
        let ds = f.run(&c, CleanupMode::Report, &quiet());
        did(&ds, "plain-repo", Action::WouldRemove);
    }
    let ds = f.clean();
    for n in ["plain-repo", "bare-repo"] {
        did(&ds, n, Action::Removed);
    }
}

#[test]
fn our_own_reading_of_a_repositorys_config_is_not_use() {
    let mut f = Fix::new();
    let dir = repo(&f, "plain-repo");
    f.now = SystemTime::now() + 40 * DAY;
    let config = dir.join(".git/config");
    let read = filetime::FileTime::from_system_time(f.now);
    filetime::set_file_atime(&config, read).unwrap();
    assert_eq!(of(&f.clean(), "plain-repo").0, Action::Removed);
    // Anything else read there is.
    let dir = repo(&f, "read-repo");
    filetime::set_file_atime(dir.join(".git/HEAD"), read).unwrap();
    kept(&f.clean(), "read-repo", "changed in the last 7");
}

#[test]
fn a_repository_others_may_depend_on_or_with_a_remote_stays() {
    let mut f = Fix::new();
    git(
        &repo(&f, "remote-repo"),
        &["remote", "add", "origin", "https://example.com/a.git"],
    );
    git(
        &repo(&f, "local-remote"),
        &["remote", "add", "origin", "/srv/a.git"],
    );
    git(
        &repo(&f, "included"),
        &["config", "include.path", "/etc/more"],
    );
    let main = repo(&f, "has-worktree");
    let wt = f.root.join("is-worktree");
    git(&main, &["worktree", "add", "-q", wt.to_str().unwrap()]);
    let odd = repo(&f, "no-config");
    fs::remove_file(odd.join(".git/config")).unwrap();
    let linked = repo(&f, "linked-config");
    let config = linked.join(".git/config");
    fs::rename(&config, f.outside.join("config")).unwrap();
    symlink(f.outside.join("config"), &config).unwrap();
    // One repository of two has a remote.
    repo(&f, "two-repos");
    let second = f
        .file("two-repos/other/a.txt")
        .parent()
        .unwrap()
        .to_path_buf();
    git(&second, &["init", "-q"]);
    git(
        &second,
        &["remote", "add", "up", "https://example.com/b.git"],
    );
    fs::create_dir_all(f.root.join("jj-repo/.jj")).unwrap();
    f.now = SystemTime::now() + 400 * DAY;
    let before = f.names();
    let ds = f.clean();
    for n in &before {
        kept(&ds, n, "git");
    }
    assert_eq!(f.names(), before);
}

#[test]
fn every_sign_of_a_remote_or_a_dependent_keeps_a_repository() {
    let mut f = Fix::new();
    // Its own folder in the temporary one, the files elsewhere.
    let work = f.outside.join("work");
    fs::create_dir(&work).unwrap();
    fs::create_dir(f.root.join("separate-dir")).unwrap();
    let dir = f.root.join("separate-dir/gd");
    git(
        &work,
        &["init", "-q", "--separate-git-dir", dir.to_str().unwrap()],
    );
    // Remotes the way git wrote them long ago.
    for (name, file) in [
        ("old-remotes", "remotes/origin"),
        ("old-branches", "branches/origin"),
        ("more-worktrees", "worktrees/a/HEAD"),
        ("worktree-config", "config.worktree"),
    ] {
        repo(&f, name);
        f.file(&format!("{name}/repo/.git/{file}"));
    }
    for (name, config) in [
        ("upper-case", "[core]\n[REMOTE \"x\"]\nurl = /a\n"),
        ("svn-remote", "[core]\n[svn-remote \"svn\"]\n"),
        ("other-files", "[core]\nworktree = /srv/files\n"),
        (
            "included-if",
            "[core]\n[includeIf \"gitdir:/\"]\npath = /a\n",
        ),
        ("empty-config", ""),
    ] {
        fs::write(repo(&f, name).join(".git/config"), config).unwrap();
    }
    // What ordinary templates leave there says nothing.
    fs::create_dir_all(repo(&f, "plain-repo").join(".git/branches")).unwrap();
    f.now = SystemTime::now() + 400 * DAY;
    let before = f.names();
    let ds = f.clean();
    for n in before.iter().filter(|n| *n != "plain-repo") {
        kept(&ds, n, "git");
    }
    let gone = ds.iter().find(|d| d.action == Action::Removed).unwrap();
    assert!(gone.target.ends_with("plain-repo"));
    assert_eq!(gone.why, ["unchanged for 30 days, unused"]);
}
