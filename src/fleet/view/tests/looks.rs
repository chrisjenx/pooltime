//! What is said where there is little room, nothing to list, or one of a thing.

use super::*;
use crate::fleet::proto::{
    Load, NotResumed, ProfileInfo, RestartResult, ShareStatus, UpdateProblem, Usage, UsageGroup,
    WorktreeInfo,
};
use crate::fleet::view::model::ViewMode;

fn empty(machines: bool) -> App {
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.sessions.clear();
    for m in &mut snap.machines {
        m.online = machines;
        m.capabilities = vec!["dispatch".into()];
    }
    a.set_snapshot(snap);
    a
}

/// One machine on the machines screen.
fn one_machine(change: impl FnOnce(&mut MachineInfo, &mut Snapshot)) -> App {
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.machines.truncate(1);
    let mut m = snap.machines.remove(0);
    change(&mut m, &mut snap);
    snap.machines.push(m);
    a.set_snapshot(snap);
    a.mode = ViewMode::Machines;
    a
}

const LONG: &str = "acme/a-much-longer-name-of-a-project";

/// A load that `projects` make.
fn busy_with(projects: &[&str]) -> Load {
    let group = |p: &&str| UsageGroup {
        kind: "cargo".into(),
        project: Some((*p).into()),
        cores: 3.0,
        mem_bytes: 4 << 30,
        ..Default::default()
    };
    Load {
        cores: 8,
        load1: Some(9.5),
        mem_free: Some(0.2),
        usage: Some(Usage {
            cores: 7.9,
            secs: 60,
            groups: projects.iter().map(group).collect(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// A screen's words without its line breaks.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn every_shortcut_shows_whole_in_a_narrow_window_too() {
    let mut a = app();
    a.help = true;
    for w in [80, 100, 120, 200] {
        let text = screen(&a, w, 40);
        for cell in [
            "shift+↑/↓ to reorder",
            "esc to quit",
            "? to close",
            "ctrl+x to remove",
            "ctrl+p to answer in browser",
            "ctrl+] to leave a session",
        ] {
            assert!(text.contains(cell), "{w}: {cell}\n{text}");
        }
        assert!(!text.contains("to switch profiles"), "{text}");
    }
    let profile = |id: &str| ProfileInfo {
        id: id.into(),
        label: id.into(),
        ..Default::default()
    };
    a.snap.machines[0].profiles = vec![profile("one"), profile("two")];
    assert!(screen(&a, 80, 40).contains("opt+p to switch profiles"));
}

#[test]
fn an_empty_list_offers_only_what_can_be_done() {
    let text = screen(&empty(true), 100, 24);
    assert!(
        text.contains("describe a task below to start one"),
        "{text}"
    );
    assert!(text.contains("? for shortcuts"), "{text}");
    assert!(!text.contains("enter to open"), "{text}");
    assert!(!text.contains("ctrl+x"), "{text}");
    let text = screen(&empty(false), 100, 24);
    assert!(text.contains("once a machine is online"), "{text}");
    assert!(!text.contains("below to start one"), "{text}");
    assert!(!text.contains("ctrl+o"), "{text}");
}

#[test]
fn by_folder_a_rows_state_is_said_once_and_ends_in_no_dot() {
    let mut a = app();
    a.mode = ViewMode::Folder;
    let mut idle = sess("mini-1", "asleep", SessionState::Working, 60, "All read");
    idle.info.activity = Some(crate::fleet::proto::Activity {
        kind: crate::fleet::proto::ActivityKind::Idle,
        label: "idle".into(),
        ..Default::default()
    });
    let silent = sess("mini-1", "silent", SessionState::Working, 60, "");
    let mut snap = a.snap.clone();
    snap.sessions = vec![idle, silent];
    a.set_snapshot(snap);
    let text = screen(&a, 120, 24);
    let row = |name: &str| text.lines().find(|l| l.contains(name)).unwrap().to_owned();
    assert!(row("asleep").contains("Idle · All read"), "{text}");
    assert!(row("silent").contains("Working  "), "{text}");
}

#[test]
fn a_session_that_starts_in_a_new_folder_stands_under_a_title() {
    let mut a = app();
    a.mode = ViewMode::Folder;
    let mut new = sess("mini-1", "first", SessionState::Working, 1, "starting…");
    (new.info.cwd, new.info.project_dir) = Default::default();
    let none = FleetSession {
        info: crate::fleet::proto::SessionInfo {
            session_id: "other".into(),
            name: "second".into(),
            project: String::new(),
            ..new.info.clone()
        },
        ..new.clone()
    };
    new.info.project = "acme/shop".into();
    let mut snap = a.snap.clone();
    snap.sessions = vec![new, none];
    a.set_snapshot(snap);
    let text = screen(&a, 100, 24);
    let above = |name: &str| {
        let lines: Vec<&str> = text.lines().collect();
        let at = lines.iter().position(|l| l.contains(name)).unwrap();
        lines[at - 1].trim().to_owned()
    };
    assert!(above("first").contains("acme/shop"), "{text}");
    assert!(above("second").contains("no project"), "{text}");
}

#[test]
fn one_of_a_thing_is_not_called_several() {
    let tree = WorktreeInfo {
        bytes: Some(1 << 30),
        ..Default::default()
    };
    let share = ShareStatus {
        online: true,
        server: true,
        files: 1,
        ..Default::default()
    };
    let with = |trees: usize, share: ShareStatus| {
        let a = one_machine(|m, _| {
            m.resources.worktrees = vec![tree.clone(); trees];
            m.resources.share = Some(share);
        });
        screen(&a, 120, 40)
    };
    let text = with(1, share.clone());
    assert!(text.contains("1 worktree ("), "{text}");
    assert!(
        text.lines().any(|l| l.trim_end().ends_with("· 1 file")),
        "{text}"
    );
    let folders = ShareStatus {
        server: false,
        dir: "/share".into(),
        linked: 1,
        ..share
    };
    let text = with(2, folders.clone());
    assert!(text.contains("2 worktrees ("), "{text}");
    assert!(text.contains("· 1 folder linked"), "{text}");
    let text = with(
        0,
        ShareStatus {
            linked: 3,
            ..folders
        },
    );
    assert!(text.contains("· 3 folders linked"), "{text}");
}

#[test]
fn a_narrow_machines_screen_loses_no_words() {
    let share = ShareStatus {
        online: true,
        dir: "/Volumes/a-long-name-of-a-share/claude".into(),
        linked: 12,
        conflicts: vec!["a".into(), "b".into()],
        ..Default::default()
    };
    let tree = WorktreeInfo {
        bytes: Some(1 << 30),
        removable: true,
        dirty: true,
        ..Default::default()
    };
    let a = one_machine(|m, snap| {
        m.resources.share = Some(share);
        m.resources.worktrees = vec![tree; 3];
        m.load = busy_with(&["acme/shop", "acme/shop-web", LONG]);
        snap.update_problem = Some(UpdateProblem {
            machine: "another-machine".into(),
            version: "1.93.0".into(),
            waiting: vec![m.name.clone()],
            ..Default::default()
        });
    });
    for w in [50, 60, 80, 140] {
        let shown = screen(&a, w, 60);
        for project in ["acme/shop-web ", "acme/a-much-lon"] {
            let whole = |l: &str| l.contains(project) && l.contains(" 3.0 cores 4.0 GB");
            assert!(shown.lines().any(whole), "{w} {project}\n{shown}");
        }
        let text = words(&shown);
        for said in [
            "waits for another-machine to update",
            "12 folders linked · 2 conflicts kept in the share",
            "3 safe to remove (3.0 GB) · 3 with unsaved work",
            "acme/shop 3.0 cores 4.0 GB",
            "acme/shop-web 3.0 cores 4.0 GB",
            "acme/a-much-lon",
        ] {
            assert!(text.contains(said), "{w}: {said}\n{text}");
        }
    }
}

#[test]
fn the_way_to_the_machines_is_as_many_presses_as_it_takes() {
    let failed = NotResumed {
        session_id: "gone".into(),
        name: "gone".into(),
        ..Default::default()
    };
    let mut a = app();
    let mut snap = a.snap.clone();
    snap.machines[0].online = true;
    snap.machines[0].restart = Some(RestartResult {
        failed: vec![failed.clone(), failed],
        ..Default::default()
    });
    a.set_snapshot(snap);
    let (now, key) = (
        Instant::now(),
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL),
    );
    assert!(screen(&a, 100, 24).contains("ctrl+s twice to see the machines"));
    let narrow = screen(&a, 50, 24);
    let ends = |l: &str| l.trim_end().ends_with("did not resume · ctrl+s twice");
    assert!(narrow.lines().any(ends), "{narrow}");
    a.handle_key(key, now);
    assert!(screen(&a, 100, 24).contains("· ctrl+s to see the machines"));
    a.handle_key(key, now);
    assert_eq!(a.mode, ViewMode::Machines);
}

/// A machine is there, and none that takes a new session: no task is asked for.
#[test]
fn an_empty_list_asks_for_no_task_that_nobody_would_take() {
    let mut a = empty(true);
    assert!(screen(&a, 100, 24).contains("describe a task below to start one"));
    for m in &mut a.snap.machines {
        m.capabilities.retain(|c| c != "dispatch");
    }
    let text = screen(&a, 100, 24);
    assert!(
        text.contains("no sessions yet: no machine that is online takes new ones"),
        "{text}"
    );
    assert!(!text.contains("describe a task below"), "{text}");
}
