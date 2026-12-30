use super::super::What;
use super::*;

const SIM: &str = "81124D84-ABB2-4158-8844-4BC3875B4860";

fn proc(pid: u32, ppid: u32, kind: &str, session: Option<&str>, names: &[&str]) -> Proc {
    Proc {
        pid,
        ppid,
        start_id: 1,
        what: What {
            kind: kind.into(),
            session: session.map(str::to_owned),
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            ..What::default()
        },
        ..Proc::default()
    }
}

fn at() -> HashMap<String, String> {
    [
        ("a", "/g/app/.claude/worktrees/w"),
        ("c", "/g/lib"),
        ("z", "/g/z"),
    ]
    .map(|(id, f)| (id.to_owned(), f.to_owned()))
    .into()
}

fn sim(session: Option<&str>) -> Proc {
    let mut p = proc(100, 1, "ios simulator", session, &[SIM]);
    p.what.device = Some(SIM.into());
    p
}

fn others(s: &Simulators) -> Vec<&str> {
    s.users()[SIM].others.iter().map(String::as_str).collect()
}

#[test]
fn device_ids_are_found_wherever_a_command_names_them() {
    let id = |s: &str| named(&["xcodebuild", s]);
    assert_eq!(id(&format!("platform=iOS Simulator,id={SIM}")), [SIM]);
    assert_eq!(id(&format!("eval 'simctl boot {SIM}' && {SIM}")), [SIM]);
    // A session's id, and what is longer than one.
    assert!(id(&SIM.to_lowercase()).is_empty());
    assert!(id(&format!("{SIM}0")).is_empty());
}

#[test]
fn a_simulator_belongs_to_who_booted_it_and_whose_commands_name_it() {
    let claudes = HashMap::from([(10, "b".to_owned())]);
    let mut s = Simulators::default();
    let look = [
        sim(Some("a")),
        proc(10, 1, "claude", None, &[]),
        proc(11, 10, "zsh", None, &[]),
        proc(12, 11, "simctl", None, &[SIM]),
        proc(13, 1, "xcode build", Some("c"), &[SIM]),
        proc(14, 1, "xcode build", Some("a"), &[SIM]),
        // Nobody's session, and another simulator.
        proc(15, 1, "tail", None, &[SIM]),
        proc(16, 11, "simctl", None, &["0"]),
    ];
    s.note(&look, &claudes, &at());
    assert_eq!(s.users()[SIM].booted.as_deref(), Some("a"));
    assert_eq!(others(&s), ["b", "c"]);
    let folders: Vec<&String> = s.users()[SIM].folders.iter().collect();
    assert_eq!(folders, ["/g/app", "/g/lib"]);
    // Kept once the commands have ended, and through a look that failed.
    s.note(&[sim(Some("a"))], &claudes, &at());
    s.note(&[], &claudes, &at());
    assert_eq!(others(&s), ["b", "c"]);
    // Booted again: whoever used it before is no matter.
    let mut again = sim(Some("d"));
    again.start_id = 2;
    s.note(&[again], &claudes, &at());
    assert_eq!(s.users()[SIM].booted.as_deref(), Some("d"));
    assert!(others(&s).is_empty());
    s.note(&[proc(10, 1, "claude", None, &[])], &claudes, &at());
    assert!(s.users().is_empty());
}

#[test]
fn a_session_not_known_yet_is_named_once_it_is() {
    let mut s = Simulators::default();
    let claude = proc(10, 1, "claude", None, &[]);
    let command = proc(12, 10, "simctl", None, &[SIM]);
    s.note(
        &[sim(None), claude.clone(), command],
        &HashMap::new(),
        &at(),
    );
    assert_eq!(s.users()[SIM].unnamed, BTreeSet::from([10]));
    let named = HashMap::from([(10, "b".to_owned())]);
    s.note(&[sim(None), claude.clone()], &named, &at());
    assert_eq!(others(&s), ["b"]);
    assert!(s.users()[SIM].unnamed.is_empty());
    // One that ended without ever being named uses it no more.
    let command = proc(12, 11, "simctl", None, &[SIM]);
    let other = proc(11, 1, "claude", None, &[]);
    s.note(&[sim(None), other, command], &named, &at());
    s.note(&[sim(None)], &named, &at());
    assert!(s.users()[SIM].unnamed.is_empty());
}

#[test]
fn who_uses_a_simulator_outlives_a_restart() {
    let d = tempfile::tempdir().unwrap();
    let mut s = Simulators::load(d.path());
    let command = proc(13, 1, "xcode build", Some("c"), &[SIM]);
    s.note(&[sim(Some("a")), command], &HashMap::new(), &at());
    let mut s = Simulators::load(d.path());
    s.note(&[sim(Some("a"))], &HashMap::new(), &at());
    assert_eq!(others(&s), ["c"]);
}

#[test]
fn a_command_that_names_no_id_may_use_any_simulator() {
    for (argv, any) in [
        (&["simctl", "io", "booted", "screenshot", "x.png"][..], true),
        (&["zsh", "-c", "xcrun simctl openurl booted http://x"], true),
        (&["xcodebuild", "-destination", "name=iPhone 17"], true),
        (&["simctl", "launch", SIM, "app"], false),
        (&["cargo", "test"], false),
    ] {
        assert_eq!(names_none(argv), any, "{argv:?}");
    }
    let mut command = proc(12, 1, "simctl", Some("b"), &[]);
    command.what.any_simulator = true;
    let mut s = Simulators::default();
    s.note(&[sim(Some("a")), command], &HashMap::new(), &at());
    assert_eq!(others(&s), ["b"]);
}

#[test]
fn every_folder_and_worktree_of_a_repository_is_one_checkout() {
    let d = tempfile::tempdir().unwrap();
    let path = |p: &str| d.path().join(p).to_string_lossy().into_owned();
    for p in ["app/.git/worktrees/w", "app/ios", "apart/ios", "plain/x"] {
        std::fs::create_dir_all(d.path().join(p)).unwrap();
    }
    let link = format!("gitdir: {}\n", path("app/.git/worktrees/w"));
    std::fs::write(d.path().join("apart/.git"), link).unwrap();
    for p in [
        "app",
        "app/ios",
        "app/.claude/worktrees/gone/ios",
        "apart/ios",
    ] {
        assert_eq!(checkout(&path(p)), path("app"), "{p}");
    }
    assert_eq!(checkout(&path("plain/x")), path("plain/x"));
}
