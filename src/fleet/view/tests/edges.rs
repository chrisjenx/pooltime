//! Keys and events that come where they are easily forgotten: in another field, while a session
//! starts, on one whose machine is away.

use crossterm::event::MouseEventKind;

use super::*;
use crate::fleet::proto::{server_capability, ProfileInfo};
use crate::fleet::view::app::{Action, Pointer};
use crate::fleet::view::model::{Group, GroupKey, ViewMode};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn typed(a: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        a.handle_key(key(KeyCode::Char(c)), now);
    }
}

fn prompt_of(action: Action) -> String {
    match action {
        Action::Dispatch { prompt, .. } => prompt,
        other => panic!("not started: {other:?}"),
    }
}

fn status(a: &App, now: Instant) -> String {
    a.status_now(now)
        .map(|s| s.text.clone())
        .unwrap_or_default()
}

/// The names in the list, from the top.
fn names(a: &App) -> Vec<String> {
    let name = |id: &String| {
        let s = a.snap.sessions.iter().find(|s| s.info.session_id == *id);
        s.unwrap().info.name.clone()
    };
    a.session_ids().iter().map(name).collect()
}

#[test]
fn a_task_keeps_its_lines_and_indents() {
    let now = Instant::now();
    for (text, want) in [
        ("fix this:\n  def a():\n    return 1", None),
        ("a  b\n\n- c\n\t- d", None),
        ("@app fix\n  this", Some("fix\n  this")),
        ("fix @app\n  this", Some("fix\n  this")),
        ("fix\n  @app\nthis", Some("fix\nthis")),
        ("@app\n\nfix\n\nthis", Some("fix\n\nthis")),
        ("fix @mini-1 @app this", Some("fix this")),
        ("fix this @mini-1 @app", Some("fix this")),
    ] {
        let mut a = app();
        a.input.set(text);
        let got = prompt_of(a.handle_key(key(KeyCode::Enter), now));
        assert_eq!(got, want.unwrap_or(text), "{text:?}");
    }
}

#[test]
fn pasted_lines_stay_lines_however_the_terminal_ends_them() {
    let now = Instant::now();
    for pasted in [
        "one\ntwo\n  three",
        "one\rtwo\r  three",
        "one\r\ntwo\r\n  three",
    ] {
        let mut a = app();
        a.paste(pasted, now);
        assert_eq!(a.input.text, "one\ntwo\n  three", "{pasted:?}");
        // In a reply too; a name has one line.
        a.input.clear();
        a.handle_key(key(KeyCode::Char(' ')), now);
        a.paste(pasted, now);
        assert_eq!(a.reply.text, "one\ntwo\n  three", "{pasted:?}");
        let mut a = app();
        a.handle_key(ctrl('r'), now);
        a.handle_key(ctrl('u'), now);
        a.paste(pasted, now);
        assert_eq!(a.renaming.unwrap().1.text, "one two   three", "{pasted:?}");
    }
}

#[test]
fn a_slash_in_the_middle_of_a_text_with_accents_offers_no_commands() {
    for before in ["éé ", "👍 ", "ok ", "日本 "] {
        let mut a = app();
        a.input.set(&format!("{before}/co"));
        assert!(a.suggestions().is_empty(), "{before:?}");
    }
    let mut a = app();
    a.input.set("/co");
    assert!(!a.suggestions().is_empty());
}

#[test]
fn a_repo_written_out_is_the_one_that_enter_takes() {
    let mut a = app();
    let mut snap = fleet();
    let repo = |name: &str| Repo {
        name: name.into(),
        path: format!("/r/{name}"),
        project: None,
    };
    snap.machines[0].repos = vec![repo("app-web"), repo("app"), repo("my-app")];
    a.set_snapshot(snap);
    a.input.set("@app");
    let all: Vec<String> = a.suggestions().into_iter().map(|s| s.text).collect();
    assert_eq!(all, ["@app", "@app-web", "@my-app"]);
}

#[test]
fn a_task_comes_back_when_its_start_fails_after_a_long_clone() {
    let (mut a, now) = (app(), Instant::now());
    a.input.set("look at\nthe logs");
    let action = a.handle_key(key(KeyCode::Enter), now);
    let Action::Dispatch { client_ref, .. } = action else {
        panic!("{action:?}")
    };
    // Lists go on coming meanwhile.
    let later = now + Duration::from_secs(200);
    a.keep_started(later);
    assert!(names(&a).contains(&"look at the logs".to_owned()));
    a.start_failed(&client_ref, later);
    assert_eq!(a.input.text, "look at\nthe logs");
    assert!(!names(&a).contains(&"look at the logs".to_owned()));
}

#[test]
fn a_session_still_starting_is_not_changed_and_says_so() {
    let (mut a, now) = (app(), Instant::now());
    a.input.set("look at the logs");
    a.handle_key(key(KeyCode::Enter), now);
    a.snap.server_capabilities = vec![
        server_capability::AUTOMATED.into(),
        server_capability::RESPAWN.into(),
    ];
    let before = names(&a);
    let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
    for k in [ctrl('t'), ctrl('r'), ctrl('l'), ctrl('x'), ctrl('x'), alt_a] {
        a.status = None;
        assert_eq!(a.handle_key(k, now), Action::None, "{k:?}");
        assert!(status(&a, now).contains("is still starting"), "{k:?}");
        assert!(a.renaming.is_none());
        assert_eq!(names(&a), before, "{k:?}");
    }
    a.handle_key(key(KeyCode::Char(' ')), now);
    typed(&mut a, "and more", now);
    assert_eq!(a.handle_key(key(KeyCode::Enter), now), Action::None);
    assert!(status(&a, now).contains("is still starting"));
    assert_eq!(a.reply.text, "and more");
}

#[test]
fn what_is_refused_for_an_offline_session_is_not_shown_as_done() {
    let now = Instant::now();
    let away = || {
        let mut a = app();
        let mut snap = fleet();
        for s in &mut snap.sessions {
            s.offline_since = Some(NOW);
        }
        snap.server_capabilities = vec![server_capability::AUTOMATED.into()];
        a.set_snapshot(snap);
        a.select(&RowId::session("mini-1-mac studio speedup"));
        a
    };
    let mut a = away();
    let before = names(&a);
    assert!(matches!(a.handle_key(ctrl('t'), now), Action::Pin(..)));
    assert_eq!(names(&a), before);
    a.handle_key(ctrl('r'), now);
    typed(&mut a, "X", now);
    assert!(matches!(
        a.handle_key(key(KeyCode::Enter), now),
        Action::Rename(..)
    ));
    assert_eq!(names(&a), before);
    let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
    assert!(matches!(
        a.handle_key(alt_a, now),
        Action::Automated(_, true)
    ));
    assert!(a.snap.sessions.iter().all(|s| s.info.automated.is_none()));
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT);
    assert!(matches!(a.handle_key(down, now), Action::Reorder(_)));
    assert_eq!(names(&a), before);
    // A removal that an older server refuses: the row is there again.
    a.handle_key(ctrl('x'), now);
    let removal = a.handle_key(ctrl('x'), now);
    assert_ne!(names(&a), before);
    a.refused(removal, "mini-1 is offline".into(), now);
    assert_eq!(names(&a), before);
}

#[test]
fn a_name_the_fleet_refuses_gives_way_to_the_old_one() {
    let (mut a, now) = (app(), Instant::now());
    a.select(&RowId::session("laptop-api refactor"));
    a.handle_key(ctrl('r'), now);
    typed(&mut a, " two", now);
    a.handle_key(key(KeyCode::Enter), now);
    assert!(names(&a).contains(&"api refactor two".to_owned()));
    a.change_failed("laptop-api refactor");
    assert!(names(&a).contains(&"api refactor".to_owned()));
}

#[test]
fn ctrl_c_clears_the_field_that_is_typed_in_before_it_offers_to_quit() {
    let (mut a, now) = (app(), Instant::now());
    a.handle_key(key(KeyCode::Char(' ')), now);
    typed(&mut a, "half a reply", now);
    assert_eq!(a.handle_key(ctrl('c'), now), Action::None);
    assert!(a.peek && a.reply.is_empty());
    assert!(!status(&a, now).contains("exit"));
    a.handle_key(ctrl('y'), now);
    assert_eq!(a.reply.text, "half a reply");

    let mut a = app();
    a.handle_key(ctrl('f'), now);
    typed(&mut a, "old", now);
    assert_eq!(a.handle_key(ctrl('c'), now), Action::None);
    assert!(!a.finding && a.filter_text.is_empty());
    assert_eq!(names(&a).len(), fleet().sessions.len());

    let mut a = app();
    a.handle_key(ctrl('r'), now);
    assert_eq!(a.handle_key(ctrl('c'), now), Action::None);
    assert!(a.renaming.is_none());
    // With nothing typed anywhere, twice quits.
    assert_eq!(a.handle_key(ctrl('c'), now), Action::None);
    assert_eq!(a.handle_key(ctrl('c'), now), Action::Quit);
}

#[test]
fn a_second_ctrl_c_is_asked_for_only_while_it_would_quit() {
    let (mut a, now) = (app(), Instant::now());
    a.handle_key(ctrl('c'), now);
    assert_eq!(status(&a, now), "Press Ctrl-C again to exit");
    // It would clear a letter typed since.
    typed(&mut a, "x", now);
    assert_eq!(status(&a, now), "");
    assert_eq!(a.handle_key(ctrl('c'), now), Action::None);
    a.handle_key(ctrl('c'), now);
    assert_eq!(status(&a, now), "Press Ctrl-C again to exit");
    let later = now + Duration::from_secs(2);
    assert_eq!(status(&a, later), "");
    assert_eq!(a.handle_key(ctrl('c'), later), Action::None);
}

#[test]
fn the_wheel_does_not_take_the_cursor_off_a_name_being_typed() {
    let (mut a, now) = (app(), Instant::now());
    a.select(&RowId::session("laptop-api refactor"));
    a.handle_key(ctrl('r'), now);
    typed(&mut a, " two", now);
    a.handle_mouse(MouseEventKind::ScrollDown, Pointer::Nothing, now);
    let action = a.handle_key(key(KeyCode::Enter), now);
    assert!(matches!(action, Action::Rename(_, name) if name == "api refactor two"));
}

#[test]
fn p_is_a_letter_where_there_are_no_profiles_to_switch_between() {
    let now = Instant::now();
    for profiles in [0, 1] {
        let mut a = app();
        let mut snap = fleet();
        let profile = |_| ProfileInfo {
            id: "default".into(),
            ..Default::default()
        };
        snap.machines[0].profiles = (0..profiles).map(profile).collect();
        a.set_snapshot(snap);
        typed(&mut a, "please", now);
        assert_eq!(a.input.text, "please", "{profiles}");
    }
}

#[test]
fn by_folder_a_session_is_not_moved_where_nobody_sees_it() {
    let (mut a, now) = (app(), Instant::now());
    a.handle_key(ctrl('s'), now);
    assert_eq!(a.mode, ViewMode::Folder);
    a.select(&RowId::session("laptop-old-3"));
    let before = names(&a);
    for code in [KeyCode::Up, KeyCode::Down] {
        let k = KeyEvent::new(code, KeyModifiers::SHIFT);
        assert_eq!(a.handle_key(k, now), Action::None);
        assert!(
            status(&a, now).contains("ctrl+s twice"),
            "{}",
            status(&a, now)
        );
        assert_eq!(names(&a), before);
    }
}

#[test]
fn a_paused_assistants_session_can_be_made_ones_own() {
    let (mut a, now) = (app(), Instant::now());
    let mut snap = fleet();
    snap.server_capabilities = vec![server_capability::AUTOMATED.into()];
    snap.sessions[0].info.handed_over = true;
    a.set_snapshot(snap);
    a.select(&RowId::session("laptop-SSE:RVRoutes"));
    a.help = true;
    assert!(screen(&a, 140, 30).contains("opt+a to make yours"));
    let alt_a = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::ALT);
    assert!(matches!(
        a.handle_key(alt_a, now),
        Action::Automated(_, false)
    ));
}

#[test]
fn the_choice_under_the_cursor_shows_in_a_low_window() {
    let (mut a, now) = (app(), Instant::now());
    let mut snap = fleet();
    snap.machines = (1..=20)
        .map(|i| {
            let mut m = machine(&format!("mini-{i:02}"), "m", true);
            m.capabilities = vec!["dispatch".into()];
            m
        })
        .collect();
    a.set_snapshot(snap);
    for h in [12, 15, 18, 24, 40] {
        a.place = None;
        a.handle_key(ctrl('o'), now);
        let n = a.place_choices().unwrap().0.len();
        for i in 0..n {
            let (all, index) = a.place_choices().unwrap();
            let text = screen(&a, 100, h);
            let picked = format!("  ❯ {}", all[index].label);
            assert!(text.contains(&picked), "{h}: {picked} of {i}: {text}");
            // What it says of those out of sight is true.
            let more = text.lines().find(|l| l.trim_start().starts_with('↓'));
            if index + 1 == n {
                assert_eq!(more, None, "{h}: {text}");
            }
            a.handle_key(key(KeyCode::Down), now);
        }
        a.handle_key(key(KeyCode::Esc), now);
    }
}

#[test]
fn two_quick_names_that_are_both_refused_leave_the_first() {
    let (mut a, now) = (app(), Instant::now());
    let id = "laptop-api refactor";
    a.select(&RowId::session(id));
    let name_of = |a: &App| {
        let s = a.snap.sessions.iter().find(|s| s.info.session_id == id);
        s.unwrap().info.name.clone()
    };
    let was = name_of(&a);
    for name in ["one", "two"] {
        a.handle_key(ctrl('r'), now);
        a.handle_key(ctrl('u'), now);
        typed(&mut a, name, now);
        let sent = a.handle_key(key(KeyCode::Enter), now);
        assert!(matches!(sent, Action::Rename(..)), "{sent:?}");
    }
    assert_eq!(name_of(&a), "two");
    a.change_failed(id);
    a.change_failed(id);
    assert_eq!(name_of(&a), was);
}

#[test]
fn a_group_is_removed_without_what_is_still_starting_in_it() {
    let (mut a, now) = (app(), Instant::now());
    a.input.set("look at the logs");
    a.handle_key(key(KeyCode::Enter), now);
    a.select(&RowId::Header(GroupKey::State(Group::Working)));
    a.handle_key(ctrl('x'), now);
    let Action::Remove(gone) = a.handle_key(ctrl('x'), now) else {
        panic!("nothing to remove")
    };
    assert!(!gone.is_empty());
    let starting = |s: &FleetSession| crate::fleet::view::app::is_starting(&s.info.session_id);
    assert!(!gone.iter().any(starting));
}

#[test]
fn ctrl_c_closes_the_move_picker() {
    let (mut a, now) = (movable(), Instant::now());
    a.handle_key(ctrl('g'), now);
    assert!(a.move_pick.is_some());
    a.handle_key(ctrl('c'), now);
    assert!(a.move_pick.is_none());
    assert_eq!(status(&a, now), "");
}

#[test]
fn a_name_goes_back_to_the_one_the_fleet_has() {
    let (mut a, now) = (app(), Instant::now());
    let id = "laptop-api refactor";
    a.select(&RowId::session(id));
    let mut listed = a.snap.clone();
    for name in ["one", "two"] {
        a.handle_key(ctrl('r'), now);
        a.handle_key(ctrl('u'), now);
        typed(&mut a, name, now);
        a.handle_key(key(KeyCode::Enter), now);
    }
    // The fleet took the first and lists it, then refuses the second.
    let s = &mut listed.sessions;
    let s = s.iter_mut().find(|s| s.info.session_id == id).unwrap();
    s.info.name = "one".into();
    a.set_snapshot(listed);
    a.change_failed(id);
    assert!(names(&a).contains(&"one".to_owned()), "{:?}", names(&a));
}
