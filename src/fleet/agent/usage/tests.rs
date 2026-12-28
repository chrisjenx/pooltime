use super::*;

const NOW: u64 = 1_000_000_000;
const STEP: Duration = Duration::from_secs(10);

fn proc(pid: u32, ppid: u32, kind: &str, cpu_secs: f64) -> Proc {
    Proc {
        pid,
        ppid,
        started_ms: NOW - 3_600_000,
        start_id: 1,
        cpu_ns: (cpu_secs * 1e9) as u64,
        mem_bytes: 1 << 30,
        what: What {
            kind: kind.into(),
            ..What::default()
        },
        ..Proc::default()
    }
}

/// A program run by its full path, as `argv[0]` usually has it.
fn what(argv: &[&str]) -> What {
    classify(argv.first().unwrap_or(&""), argv, std::iter::empty())
}

fn cores(u: &Usage, kind: &str) -> f64 {
    u.groups
        .iter()
        .find(|g| g.kind == kind)
        .map_or(0.0, |g| g.cores)
}

#[test]
fn known_programs_are_named() {
    let emu = "/sdk/emulator/qemu/darwin-aarch64/qemu-system-aarch64-headless";
    let w = what(&[emu, "-avd", "pixel", "-no-window", "-gpu", "host"]);
    assert_eq!(
        (w.kind.as_str(), w.detail.as_deref()),
        ("emulator", Some("pixel"))
    );
    assert_eq!(w.warning, None);
    assert_eq!(
        what(&[emu, "@fold", "-port", "5580"]).detail.as_deref(),
        Some("fold")
    );
    let java = "/jdk/bin/java";
    for (argv, kind) in [
        (
            vec![
                java,
                "-cp",
                "x",
                "org.gradle.launcher.daemon.bootstrap.GradleDaemon",
                "9.9",
            ],
            "gradle daemon",
        ),
        (
            vec![java, "org.jetbrains.kotlin.daemon.KotlinCompileDaemon"],
            "kotlin daemon",
        ),
        (vec!["/u/.local/share/claude/versions/2.1.357"], "claude"),
        (
            vec!["/x/iOS 27.simruntime/Contents/SpringBoard"],
            "ios simulator",
        ),
        (vec![java, "-jar", "x.jar", "--password", "hunter2"], "java"),
        (vec![], "unnamed"),
    ] {
        let w = what(&argv);
        assert_eq!(w.kind, kind, "{argv:?}");
        assert!(!format!("{w:?}").contains("hunter2"));
    }
    let sim = what(&[
        "/L/CoreSimulator/Profiles/x.simruntime/sbin/launchd_sim",
        "/U/x/Library/Developer/CoreSimulator/Devices/AB-1/data/var/x.plist",
    ]);
    assert_eq!(
        (sim.kind.as_str(), sim.detail.as_deref()),
        ("ios simulator", Some("AB-1"))
    );
    assert_eq!(sim.device.as_deref(), Some("AB-1"));
    let app = |at: &str| {
        let exe = format!("/U/x/Library/Developer/CoreSimulator/Devices/AB-1/data/{at}");
        what(&[&exe])
    };
    let mine = app("Containers/Bundle/Application/CD/My.app/My");
    assert!(mine.installed_app && mine.device.is_none());
    assert!(!app("other/tool").installed_app);
}

/// Programs that rewrite their title put their whole command line in `argv[0]`.
#[test]
fn a_rewritten_title_never_leaks_arguments() {
    for (exe, title, kind) in [
        (
            "/opt/chrome/chrome",
            "/opt/chrome/chrome --type=renderer --user-data-dir=/h/x --token=hunter2",
            "chrome",
        ),
        ("/usr/bin/tool", "/usr/bin/tool --password hunter2", "tool"),
        (
            "/x/2.1.3/claude",
            "claude bg-spare --bg-spare /tmp/hunter2",
            "claude",
        ),
        // Even when the kernel's own path is no use.
        ("tool --password hunter2", "", "tool"),
        ("tool=hunter2", "", "tool"),
    ] {
        let w = classify(exe, &[title], std::iter::empty());
        assert_eq!(w.kind, kind);
        assert!(!format!("{w:?}").contains("hunter2"), "{w:?}");
    }
}

#[test]
fn a_process_that_became_another_program_is_read_again() {
    let mut looker = platform::Looker::default();
    let me = std::process::id();
    let find = |l: &mut platform::Looker| l.look().into_iter().find(|p| p.pid == me).unwrap();
    let real = find(&mut looker);
    let stale = What {
        kind: "stale".into(),
        ..What::default()
    };
    looker
        .known
        .insert((me, real.start_id), ("sh".into(), stale));
    assert_eq!(find(&mut looker).what, real.what);
}

#[test]
fn an_emulator_that_draws_on_the_cpu_is_warned_about() {
    let warned = |rest: &[&str]| {
        let mut argv = vec!["/e/qemu-system-aarch64-headless", "-avd", "p"];
        argv.extend(rest);
        what(&argv).warning.is_some()
    };
    assert!(warned(&["-no-window"]));
    assert!(warned(&["-no-window", "-gpu", "swiftshader_indirect"]));
    assert!(!warned(&["-no-window", "-gpu", "host"]));
    // With a window the default is the graphics card.
    assert!(!warned(&[]));
}

#[test]
fn only_the_session_id_is_read_from_the_environment() {
    let env = ["API_TOKEN=hunter2", "CLAUDE_CODE_SESSION_ID=ab12-cd", "X=1"];
    let w = classify("/bin/node", &["node"], env.into_iter());
    assert_eq!(w.session.as_deref(), Some("ab12-cd"));
    assert!(!format!("{w:?}").contains("hunter2"));
    let odd = classify(
        "/bin/node",
        &["node"],
        ["CLAUDE_CODE_SESSION_ID=not an id"].into_iter(),
    );
    assert_eq!(odd.session, None);
}

#[test]
fn what_may_be_stopped_is_told_from_what_looks_like_it() {
    let emu = |argv: &[&str]| what(&[&["/e/qemu-system-aarch64", "-avd", "p"], argv].concat());
    assert!(emu(&["-no-window"]).windowless && !emu(&[]).windowless);
    let worker = "worker.org.gradle.process.internal.worker.GradleWorkerMain";
    let gradle = |name: &str| what(&["/j/bin/java", "-cp", "x", worker, name]).kind;
    assert_eq!(gradle("Gradle Test Executor 12"), "gradle tests");
    // Compilers that a shared Gradle daemon lends to other builds.
    assert_eq!(gradle("Gradle Worker Daemon 3"), "java");
}

#[test]
fn a_folder_names_its_project_and_worktree() {
    let repos = [("app".to_owned(), PathBuf::from("/g/application"))];
    let at = |p: &str| place(Path::new(p), &repos);
    let s = |x: &str| Some(x.to_owned());
    assert_eq!(
        at("/g/application/.claude/worktrees/fix/web"),
        (s("app"), s("fix"))
    );
    assert_eq!(at("/g/application/web"), (s("app"), None));
    assert_eq!(at("/g/other/.claude/worktrees/w1"), (s("other"), s("w1")));
    assert_eq!(at("/"), (None, None));
}

#[test]
fn use_is_averaged_over_the_window() {
    let mut m = Meter::default();
    let mut cpu = 100.0;
    let mut add = |m: &mut Meter, secs: f64| {
        cpu += secs;
        m.add(
            vec![proc(5, 1, "java", cpu)],
            STEP,
            Some(60_000_000_000),
            &[],
            NOW,
        )
    };
    // The time it used before anyone looked is not counted.
    assert_eq!(add(&mut m, 0.0), None);
    assert_eq!(cores(&add(&mut m, 40.0).unwrap(), "java"), 4.0);
    let u = add(&mut m, 0.0).unwrap();
    assert_eq!(
        (cores(&u, "java"), u.cores, u.other_cores, u.secs),
        (2.0, 6.0, 4.0, 20)
    );
    for _ in 0..3 {
        add(&mut m, 0.0);
    }
    assert_eq!(cores(&add(&mut m, 0.0).unwrap(), "java"), 0.0);
}

#[test]
fn short_lived_children_count_once_toward_their_parent() {
    let mut m = Meter::default();
    let shell = |child_secs: u64| Proc {
        child_ns: child_secs * 1_000_000_000,
        ..proc(5, 1, "zsh", 0.0)
    };
    let step = |m: &mut Meter, ps| m.add(ps, STEP, None, &[], NOW);
    step(&mut m, vec![shell(0), proc(6, 5, "java", 500.0)]);
    // One that came and went between samples.
    let u = step(&mut m, vec![shell(10), proc(6, 5, "java", 500.0)]).unwrap();
    assert_eq!(cores(&u, "zsh"), 1.0);
    // The long one ends, its parent not having reaped it yet, then reaps it: no spike.
    step(&mut m, vec![shell(10)]);
    let u = step(&mut m, vec![shell(511)]).unwrap();
    assert!((cores(&u, "zsh") - 11.0 / 30.0).abs() < 1e-6, "{u:?}");
}

/// A parent that ignores its children's end never gets their time: what waits for it runs out,
/// so later children count again.
#[test]
fn a_parent_that_never_reaps_hides_nothing_for_long() {
    let mut m = Meter::default();
    let shell = |child_secs: u64| Proc {
        child_ns: child_secs * 1_000_000_000,
        ..proc(5, 1, "zsh", 0.0)
    };
    let step = |m: &mut Meter, ps| m.add(ps, STEP, None, &[], NOW);
    step(&mut m, vec![shell(0), proc(6, 5, "java", 500.0)]);
    for _ in 0..=WINDOW + 1 {
        step(&mut m, vec![shell(0)]);
    }
    let u = step(&mut m, vec![shell(40)]).unwrap();
    assert_eq!(cores(&u, "zsh"), 1.0);
}

#[test]
fn what_runs_under_claude_code_is_attached() {
    let ps = [
        proc(5, 1, "claude", 0.0),
        proc(6, 5, "zsh", 0.0),
        proc(7, 6, "emulator", 0.0),
        proc(8, 1, "emulator", 0.0),
    ];
    assert_eq!(attached(&ps), [false, true, true, false]);
    // Parents that name each other end the search.
    assert_eq!(
        attached(&[proc(2, 3, "b", 0.0), proc(3, 2, "c", 0.0)]),
        [false, false]
    );
}

#[test]
fn an_old_process_first_seen_late_brings_no_past_time() {
    let mut m = Meter::default();
    m.add(vec![proc(5, 1, "a", 1.0)], STEP, None, &[], NOW);
    let fresh = Proc {
        started_ms: NOW - 5_000,
        ..proc(8, 1, "fresh", 20.0)
    };
    let u = m
        .add(
            vec![proc(5, 1, "a", 1.0), proc(7, 1, "old", 900.0), fresh],
            STEP,
            None,
            &[],
            NOW,
        )
        .unwrap();
    assert_eq!((cores(&u, "old"), cores(&u, "fresh")), (0.0, 2.0));
}

#[test]
fn a_process_that_says_nothing_belongs_where_its_parent_does() {
    let mut session = proc(5, 1, "zsh", 0.0);
    session.what.session = Some("s1".into());
    session.cwd = Some("/g/app/.claude/worktrees/w".into());
    let mut child = proc(6, 5, "java", 0.0);
    child.cwd = Some("/".into());
    let mut sim = proc(7, 1, "ios simulator", 0.0);
    sim.what.detail = Some("iPhone".into());
    let app = proc(8, 7, "MyApp", 0.0);
    let k = keys(&[session, child, sim.clone(), app], &[]);
    assert_eq!(
        (k[1].session.as_deref(), k[1].worktree.as_deref()),
        (Some("s1"), Some("w"))
    );
    assert_eq!(k[2], k[3]);
    // Parents that name each other end the search.
    keys(
        &[
            proc(1, 2, "a", 0.0),
            proc(2, 3, "b", 0.0),
            proc(3, 2, "c", 0.0),
        ],
        &[],
    );
}

#[test]
fn a_long_list_keeps_the_busiest_and_the_biggest() {
    let mut m = Meter::default();
    let all = |secs: f64| -> Vec<Proc> {
        (0..60)
            .map(|i| {
                let mut p = proc(i + 2, 1, &format!("p{i}"), secs * f64::from(i));
                if i == 0 {
                    p.mem_bytes = 20 << 30;
                }
                p
            })
            .collect()
    };
    m.add(all(0.0), STEP, None, &[], NOW);
    let u = m.add(all(1.0), STEP, None, &[], NOW).unwrap();
    assert!(u.groups.len() <= MAX_GROUPS);
    assert_eq!(u.groups[0].kind, "p59");
    assert!(u.groups.iter().any(|g| g.kind == "p0"));
    let shown: f64 = u.groups.iter().map(|g| g.cores).sum();
    assert!((shown + u.other_cores - u.cores).abs() < 1e-6);
}

#[test]
fn kernel_argument_blocks_split() {
    let mut buf = 2i32.to_ne_bytes().to_vec();
    buf.extend(b"/bin/x\0\0\0\0x\0-v\0A=1\0B=2\0");
    let (exe, argv, env) = split_args(&buf);
    assert_eq!(exe, "/bin/x");
    assert_eq!(argv, ["x", "-v"]);
    assert_eq!(env.take(2).collect::<Vec<_>>(), ["A=1", "B=2"]);
    assert!(split_args(b"").1.is_empty());
    assert!(split_args(&(-1i32).to_ne_bytes()).1.is_empty());
}

#[test]
fn proc_files_parse() {
    let line = "42 (a (b) c) S 7 1 1 0 -1 0 0 0 0 0 100 20 30 4 20 0 1 0 555 9999 250 0";
    assert_eq!(
        parse_stat(line),
        Some(Stat {
            name: "a (b) c".into(),
            ppid: 7,
            own_ticks: 120,
            child_ticks: 34,
            start_ticks: 555,
            rss_pages: 250
        })
    );
    assert_eq!(parse_stat("garbage"), None);
    assert_eq!(
        parse_busy_ticks("cpu  10 1 5 900 50 2 3 4 0 0\ncpu0 1"),
        Some(25)
    );
    assert_eq!(parse_busy_ticks("x"), None);
}

#[test]
fn a_group_is_left_behind_once_its_session_is_gone_for_a_while() {
    let group = |kind: &str, session: &str| UsageGroup {
        kind: kind.into(),
        session: Some(session.into()),
        ..UsageGroup::default()
    };
    let mut o = Owners::default();
    let t0 = Instant::now();
    let mut mark = |listed: &[&str], complete: bool, at: Duration| {
        let mut u = Usage {
            groups: vec![
                group("emulator", "gone"),
                group("emulator", "live"),
                group("emulator", "other-profile"),
                group("gradle daemon", "gone"),
                group("postgres", "gone"),
                UsageGroup {
                    attached: true,
                    ..group("emulator", "gone")
                },
            ],
            ..Usage::default()
        };
        let listed: HashMap<&str, &str> = listed
            .iter()
            .map(|id| (*id, "/g/app/.claude/worktrees/w"))
            .collect();
        o.mark(
            &mut u,
            &listed,
            &[],
            complete,
            |id| id != "other-profile",
            t0 + at,
        );
        for g in &u.groups {
            let known = listed.contains_key(g.session.as_deref().unwrap());
            assert_eq!(g.project.as_deref(), known.then_some("app"));
        }
        u.groups.iter().map(|g| g.left_behind).collect::<Vec<_>>()
    };
    let none = [false; 6];
    assert_eq!(mark(&["live"], true, Duration::ZERO), none);
    assert_eq!(
        mark(&["live"], true, MISSING_FOR),
        [true, false, false, false, false, false]
    );
    // A listing that failed for some profile proves nothing.
    assert_eq!(mark(&[], false, MISSING_FOR), none);
    // Listed again (resumed): the wait starts over.
    assert_eq!(mark(&["live", "gone"], true, MISSING_FOR), none);
    assert_eq!(mark(&["live"], true, MISSING_FOR * 2), none);
}

#[test]
fn a_simulator_with_a_user_nobody_can_name_is_never_left_behind() {
    let mut u = Usage {
        groups: vec![UsageGroup {
            kind: SIMULATOR.into(),
            device: Some("D".into()),
            ..UsageGroup::default()
        }],
        ..Usage::default()
    };
    let users = r#"{"D":{"booted":"a","unnamed":[7]}}"#;
    name_users(&mut u, &serde_json::from_str(users).unwrap());
    assert_eq!(u.groups[0].session.as_deref(), Some("a"));
    let mut o = Owners::default();
    let t0 = Instant::now();
    for at in [Duration::ZERO, MISSING_FOR * 2] {
        let ours = |id: &str| id == "a";
        o.mark(&mut u, &HashMap::new(), &[], true, ours, t0 + at);
        assert!(!u.groups[0].left_behind);
    }
    // A prompt that speaks of simulators uses none.
    assert!(!what(&["/x/claude", "run simctl boot"]).any_simulator);
    assert!(what(&["/bin/zsh", "-c", "simctl io booted"]).any_simulator);
}

#[test]
fn a_shared_simulator_is_left_behind_once_every_session_is_gone() {
    let mut o = Owners::default();
    let t0 = Instant::now();
    let mut left = |listed: &[&str], at: Duration| {
        let mut u = Usage {
            groups: vec![UsageGroup {
                kind: SIMULATOR.into(),
                device: Some("D".into()),
                ..UsageGroup::default()
            }],
            ..Usage::default()
        };
        let users = r#"{"D":{"booted":"a","others":["b"]}}"#;
        name_users(&mut u, &serde_json::from_str(users).unwrap());
        let listed: HashMap<&str, &str> = listed.iter().map(|id| (*id, "/w")).collect();
        let repos = [("app".to_owned(), PathBuf::from("/w"))];
        o.mark(&mut u, &listed, &repos, true, |_| true, t0 + at);
        // The project of whichever session is still there.
        let project = (!listed.is_empty()).then_some("app");
        assert_eq!(u.groups[0].project.as_deref(), project);
        u.groups[0].left_behind
    };
    assert!(!left(&["b"], Duration::ZERO));
    assert!(!left(&["b"], MISSING_FOR));
    assert!(!left(&[], MISSING_FOR));
    assert!(left(&[], MISSING_FOR * 2));
}

/// A session's ids change under it (`/clear`, a resume); an earlier one isn't over while any
/// session of its folder goes on.
#[test]
fn an_id_is_abandoned_only_when_nobody_in_its_folder_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("projects/-g-app");
    std::fs::create_dir_all(&project).unwrap();
    for id in ["old", "now"] {
        std::fs::write(project.join(format!("{id}.jsonl")), "").unwrap();
    }
    let dirs = [dir.path().to_owned(), dir.path().join("missing")];
    let over = |here: &[(&str, &str)]| abandoned(&dirs, "old", here);
    assert!(over(&[]));
    assert!(over(&[("elsewhere", "/g/other")]));
    // The same folder, by where a session works or by where its conversation is.
    assert!(!over(&[("unknown", "/g/app")]));
    assert!(!over(&[("now", "/g/app/.claude/worktrees/w")]));
    // Of no profile here: nothing is known about it.
    assert!(!abandoned(&dirs, "foreign", &[]));
}

#[test]
fn only_a_filter_with_no_file_waits_for_input() {
    let waits = |line: &str| {
        let argv: Vec<&str> = line.split(' ').collect();
        what(&argv).waits_for_input
    };
    for l in [
        "/usr/bin/grep -nE x",
        "/bin/cat",
        "/usr/bin/head -14",
        "/usr/bin/cut -c1-500",
        "/usr/bin/grep -n x",
        "/o/rg x",
        "/o/jq .a",
        "/usr/bin/wc -l",
    ] {
        assert!(waits(l), "{l}");
    }
    for l in [
        "/bin/cat a",
        "/usr/bin/tail -f",
        "/usr/bin/tail -n1 -F log",
        "/usr/bin/grep x a",
        "/usr/bin/grep -rn x",
        "/o/rg --files",
        "/usr/bin/grep -m1 -eREADY ./fifo",
        "/usr/bin/grep --regexp=READY ./fifo",
        "/usr/bin/grep -fpatterns ./fifo",
        "/usr/bin/tail --follow=name",
        "/bin/sleep",
        "/o/node",
        "/usr/bin/head -n 5",
    ] {
        assert!(!waits(l), "{l}");
    }
    assert!(
        what(&[
            "/bin/zsh",
            "-c",
            "source /h/.claude/shell-snapshots/s.sh && x"
        ])
        .wrapper
    );
    assert!(!what(&["/bin/zsh", "-l"]).wrapper);
}

#[test]
fn a_handed_down_socket_has_the_same_name_and_another_has_not() {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::{Command, Stdio};
    let cat = |stdin: Stdio| Command::new("cat").stdin(stdin).spawn().unwrap();
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (other_ours, other) = UnixStream::pair().unwrap();
    let mut first = cat(OwnedFd::from(theirs.try_clone().unwrap()).into());
    let mut second = cat(OwnedFd::from(theirs).into());
    let mut third = cat(OwnedFd::from(other).into());
    let mut piped = cat(Stdio::piped());
    let name = stdin_id(first.id());
    assert!(name.is_some());
    assert_eq!(stdin_id(second.id()), name);
    assert_ne!(stdin_id(third.id()), name);
    assert_eq!(stdin_id(piped.id()), None);
    drop((ours, other_ours, piped.stdin.take()));
    for c in [&mut first, &mut second, &mut third, &mut piped] {
        c.wait().unwrap();
    }
}

/// A profile that listed nothing for a while, then only some of its sessions: the others have
/// not been gone for that while.
#[test]
fn the_wait_starts_over_when_a_session_may_be_here_after_all() {
    let mut o = Owners::default();
    let t0 = Instant::now();
    let mut mark = |ours: bool, at: Duration| {
        let mut u = Usage {
            groups: vec![UsageGroup {
                kind: "emulator".into(),
                session: Some("s".into()),
                ..UsageGroup::default()
            }],
            ..Usage::default()
        };
        o.mark(&mut u, &HashMap::new(), &[], true, |_| ours, t0 + at);
        (
            u.groups[0].left_behind,
            o.missing_for(MISSING_FOR, t0 + at).count(),
        )
    };
    mark(false, Duration::ZERO);
    mark(false, MISSING_FOR * 6);
    assert_eq!(mark(true, MISSING_FOR * 6), (false, 0));
    assert_eq!(mark(true, MISSING_FOR * 7), (true, 1));
}

/// The real probes: this test's own processor time is seen, in the right unit.
#[test]
fn this_process_is_measured() {
    let mut looker = platform::Looker::default();
    let me = std::process::id();
    let mine = |l: &mut platform::Looker| l.look().into_iter().find(|p| p.pid == me).unwrap();
    let before = mine(&mut looker);
    let total = platform::total_ns().unwrap();
    let start = Instant::now();
    let mut x = 0u64;
    while start.elapsed() < Duration::from_millis(400) {
        x = std::hint::black_box(x.wrapping_add(1));
    }
    let after = mine(&mut looker);
    let used = (after.cpu_ns - before.cpu_ns) as f64 / 1e9;
    // Other tests run in this process too, and a busy machine gives it less.
    assert!((0.02..60.0).contains(&used), "{used}");
    assert!(platform::total_ns().unwrap() >= total);
    assert!(after.mem_bytes > 1 << 20);
    assert_eq!(after.cwd, std::env::current_dir().ok());
}

/// `cargo test usage_now -- --ignored --nocapture`: what this machine's screen would show.
#[test]
#[ignore = "prints this machine's use"]
fn usage_now() {
    let mut looker = platform::Looker::default();
    let mut meter = Meter::default();
    let mut last = (Instant::now(), platform::total_ns());
    let mut out = None;
    for i in 0..4 {
        let t = Instant::now();
        let procs = looker.look();
        eprintln!("{} processes in {:?}", procs.len(), t.elapsed());
        let total = platform::total_ns();
        out = meter.add(
            procs,
            t.duration_since(last.0),
            total.zip(last.1).map(|(a, b)| a - b),
            &[],
            crate::util::now_ms(),
        );
        last = (t, total);
        if i < 3 {
            std::thread::sleep(Duration::from_secs(5));
        }
    }
    let u = out.unwrap();
    println!("{:.1} cores, {:.1} other", u.cores, u.other_cores);
    for g in u.groups {
        println!(
            "{:5.2} {:6.1}G {:4} {:6}s {} {} [{}/{}] {} {}",
            g.cores,
            g.mem_bytes as f64 / (1u64 << 30) as f64,
            g.procs,
            g.age_secs,
            g.kind,
            g.detail.unwrap_or_default(),
            g.project.unwrap_or_default(),
            g.worktree.unwrap_or_default(),
            g.session
                .map(|s| s.chars().take(8).collect::<String>())
                .unwrap_or_default(),
            g.warning.unwrap_or_default(),
        );
    }
}

#[test]
fn a_shell_waits_in_a_folder_only_when_it_ends_in_that_loop() {
    let of = |exe: &str, script: &str| {
        let what = classify(exe, &["sh", "-c", script], std::iter::empty());
        what.waits_in.map(|p| p.display().to_string())
    };
    let sh = |script: &str| of("/bin/sh", script);
    let folder = Some("/var/folders/a/T/.tmpAbC123".to_owned());
    let wait = "while [ ! -e /var/folders/a/T/.tmpAbC123/go ]; do sleep 0.01; done";
    assert_eq!(sh(wait), folder);
    assert_eq!(sh(&format!("stty raw; echo READY; {wait} ")), folder);
    let deep = "until [ -f /var/folders/a/T/.tmpAbC123/x/go ]; do sleep 1; done";
    assert_eq!(sh(deep), folder);
    let mktemp = "while [ ! -s /tmp/tmp.k3J9xQ/go ]; do sleep 5; done";
    assert_eq!(sh(mktemp), Some("/tmp/tmp.k3J9xQ".to_owned()));
    assert_eq!(of("/usr/bin/node", wait), None);
    // It may be past the loop, or not at it yet and in another.
    for other in [
        "WAIT; ./deploy.sh",
        "WAIT; read x < fifo",
        ". ./watch.sh; WAIT",
        "exec sh ./watch.sh; WAIT",
        "trap ./save.sh EXIT; WAIT",
        "for i in 1 2; do ./work $i; done; WAIT",
        "(WAIT) & ./serve",
    ] {
        assert_eq!(sh(&other.replace("WAIT", wait)), None, "{other}");
    }
    for test in [
        // Names something else may give again.
        "! -e /tmp/build/done",
        "! -e /tmp/tmp.staging/ready",
        "! -e /tmp/.tmpuploads/ready",
        "! -e /tmp/tmp.build1/ready",
        "! -e /tmp/tmp.Upload/ready",
        "! -e /tmp/tmp.202612/ready",
        // Not a temporary place.
        "! -e /srv/.tmpAbC123/go",
        // The random name is the file's.
        "! -e /tmp/.tmpAbC123",
        // Not known from the command line.
        "! -e $D/.tmpAbC123/go",
        "! -e \"/tmp/.tmpAbC123/go\"",
        // It ends by itself.
        "-d /tmp/.tmpAbC123 ] && [ ! -e /tmp/.tmpAbC123/go",
    ] {
        assert_eq!(
            sh(&format!("while [ {test} ]; do sleep 1; done")),
            None,
            "{test}"
        );
    }
    let busy = "while [ ! -e /tmp/.tmpAbC123/go ]; do sleep 1; ./poll.sh; done";
    assert_eq!(sh(busy), None);
}
