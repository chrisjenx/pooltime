//! When the view may start itself again on a newer version, and what it then goes on from.

use super::super::model::ViewMode;
use super::super::upgrade::Newer;
use super::*;

fn key(a: &mut App, code: KeyCode, m: KeyModifiers, at: Instant) {
    let _ = a.handle_key(KeyEvent::new(code, m), at);
}

#[test]
fn nothing_typed_open_said_or_on_its_way_is_lost_to_a_restart() {
    let now = Instant::now();
    let typed = |a: &mut App, s: &str| {
        for c in s.chars() {
            key(a, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
    };
    let ctrl = |a: &mut App, c| key(a, KeyCode::Char(c), KeyModifiers::CONTROL, now);
    type Do<'a> = &'a dyn Fn(&mut App);
    let cases: [(&str, bool, Do); 18] = [
        ("news seen that the server doesn't know of", false, &|a| {
            a.news.see("s", 1, now)
        }),
        ("the list", true, &|_| {}),
        ("moved", true, &|a| {
            key(a, KeyCode::Down, KeyModifiers::NONE, now)
        }),
        ("by folder", true, &|a| ctrl(a, 's')),
        ("a task", false, &|a| typed(a, "fix it")),
        ("a task taken away", true, &|a| {
            typed(a, "fix it");
            ctrl(a, 'u');
        }),
        ("a reply box", false, &|a| typed(a, " ")),
        ("half a reply", false, &|a| typed(a, " yes")),
        ("the shortcuts", false, &|a| typed(a, "?")),
        ("a find", false, &|a| ctrl(a, 'f')),
        ("a rename", false, &|a| ctrl(a, 'r')),
        ("a removal's first key", false, &|a| ctrl(a, 'x')),
        ("the first ctrl+c", false, &|a| ctrl(a, 'c')),
        ("the picker of machines", false, &|a| ctrl(a, 'o')),
        ("a pin on its way", false, &|a| ctrl(a, 't')),
        ("an error", false, &|a| a.set_status("no", true, now)),
        ("no connection", false, &|a| a.connected = false),
        ("a new session to open", false, &|a| {
            a.attach_when_listed("laptop".into(), "j".into(), now)
        }),
    ];
    for (what, may, act) in cases {
        let mut a = app();
        act(&mut a);
        assert_eq!(a.settled(now), may, "{what}");
    }
    // A newer version may be what reads the server's lists.
    let mut a = app();
    a.connected = false;
    a.unreadable = true;
    assert!(a.settled(now));
    // The machines screen isn't the list.
    let mut a = app();
    ctrl(&mut a, 's');
    ctrl(&mut a, 's');
    assert_eq!(a.mode, ViewMode::Machines);
    assert!(!a.settled(now));
}

#[test]
fn a_started_session_is_waited_for() {
    let now = Instant::now();
    let mut a = app();
    a.here = Some(("o/r".into(), None));
    for c in "fix it".chars() {
        key(&mut a, KeyCode::Char(c), KeyModifiers::NONE, now);
    }
    key(&mut a, KeyCode::Enter, KeyModifiers::NONE, now);
    assert!(a.input.is_empty());
    let later = now + Duration::from_secs(20);
    assert!(!a.settled(later), "its words come back if it can't start");
}

#[test]
fn the_view_goes_on_where_it_was() {
    let now = Instant::now();
    let mut a = app();
    key(&mut a, KeyCode::Char('s'), KeyModifiers::CONTROL, now);
    key(&mut a, KeyCode::Up, KeyModifiers::NONE, now);
    key(&mut a, KeyCode::Enter, KeyModifiers::NONE, now);
    for _ in 0..3 {
        key(&mut a, KeyCode::Down, KeyModifiers::NONE, now);
    }
    for c in "half a task".chars() {
        key(&mut a, KeyCode::Char(c), KeyModifiers::NONE, now);
    }
    key(&mut a, KeyCode::Esc, KeyModifiers::NONE, now);
    key(&mut a, KeyCode::Esc, KeyModifiers::NONE, now);
    let was = screen(&a, 120, 30);
    assert!(was.contains("Cleared"), "{was}");

    let kept = serde_json::to_string(&a.kept()).unwrap();
    let mut b = App::new(Some("laptop".into()));
    b.local_cc = a.local_cc.clone();
    b.restore(serde_json::from_str(&kept).unwrap());
    b.connected = true;
    b.set_snapshot(fleet());
    assert_eq!(screen(&b, 120, 30), was);
    key(&mut b, KeyCode::Char('y'), KeyModifiers::CONTROL, now);
    assert_eq!(b.input.text, "half a task");
}

#[test]
fn a_version_that_cannot_take_over_is_said_in_one_line_that_fits() {
    let mut a = app();
    let was = screen(&a, 60, 24);
    a.newer = Some(Newer::Reopen {
        version: "1.177.10".into(),
    });
    let now = screen(&a, 60, 24);
    // A line of its own under the counts, and the list below it as it was.
    let (now, was): (Vec<&str>, Vec<&str>) = (now.lines().collect(), was.lines().collect());
    assert_eq!(now[..3], was[..3]);
    assert_eq!(
        now[3].trim(),
        "pooltime v1.177.10 is installed: reopen the view"
    );
    assert_eq!(now[4..12], was[3..11]);
}
