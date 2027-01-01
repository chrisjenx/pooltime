//! `←` goes back one step with each press, and held down only the first.

use super::levels::at;
use super::*;
use crate::fleet::view::relay::End;

impl Page_ {
    /// `←` held down for two seconds more, as a keyboard repeats it.
    fn holds_left(&mut self) {
        self.now += Duration::from_millis(500);
        for _ in 0..60 {
            assert_eq!(self.quick(KeyCode::Left), Action::None);
            self.app.page_shown(self.now);
            self.now += Duration::from_millis(33);
            self.app.left_due(self.now);
        }
    }

    /// The session that was opened from here is left by `end`, and the page is drawn again.
    fn returns(&mut self, end: &End) {
        let s = self.app.snap.sessions[0].clone();
        crate::fleet::view::away(&mut self.app, |app| app.follow(&s, end, Vec::new()));
        // It may take a while until the page stands there.
        self.now += 2 * HELD_DOWN;
        self.app.page_shown(self.now);
        self.screen();
    }
}

#[test]
fn held_down_it_closes_only_what_is_open() {
    let question = Open::Question(Key::Asked(1));
    for open in [question, Open::Request(8)] {
        let mut p = Page_::open(&day(), (120, 60));
        if let Open::Request(n) = open {
            at(&mut p, Spot::Request(n));
            p.key(KeyCode::Enter);
        }
        assert_eq!(p.page().open, Some(open));
        p.quick(KeyCode::Left);
        assert_eq!(p.page().open, None, "at once");
        p.holds_left();
        assert!(p.app.on_page());
        // Let go, the next press goes on, and needs no wait beyond that.
        p.now += HELD_DOWN;
        p.quick(KeyCode::Left);
        assert!(!p.app.on_page());
    }
}

/// From the assistant's own page to the list, and no further.
#[test]
fn held_down_it_leaves_only_the_page_behind() {
    let mut p = Page_::open(&day(), (120, 60));
    p.quick(KeyCode::Esc);
    p.ctrl('x');
    assert!(p.page().behind.is_some());
    p.quick(KeyCode::Left);
    assert!(p.page().behind.is_none());
    p.holds_left();
    assert!(p.app.on_page());
}

/// In a terminal that is slow to draw, the keys that waited are still the same press.
#[test]
fn held_down_in_a_slow_terminal_it_is_one_step() {
    let mut p = Page_::open(&day(), (120, 60));
    for _ in 0..3 {
        for _ in 0..5 {
            p.quick(KeyCode::Left);
        }
        p.app.left_due(p.now);
        p.now += 2 * HELD_DOWN;
        p.app.page_shown(p.now);
        assert!(p.app.on_page());
    }
}

/// The `←` that left the chat, or the session of a question, still held down on the page.
#[test]
fn held_down_out_of_a_session_it_stays_on_the_page_as_it_was() {
    let open = Some(Open::Question(Key::Asked(1)));
    let mut p = Page_::open(&day(), (120, 60));
    assert!(matches!(p.key(KeyCode::Tab), Action::Attach(_)));
    p.returns(&End::Returned);
    p.holds_left();
    assert_eq!(p.page().open, open);
    p.now += HELD_DOWN;
    p.quick(KeyCode::Left);
    assert_eq!(p.page().open, None);
    // Left another way, the first ← counts at once.
    let mut p = Page_::open(&day(), (120, 60));
    p.returns(&End::Detached);
    p.quick(KeyCode::Left);
    assert!(p.page().open.is_none() && p.app.on_page());
}

/// The view's loop around `←` pressed at these times, in milliseconds after the first: what is still to be
/// decided is looked at whenever nothing is typed. How many steps back were gone: none, the question that
/// was open, the page too.
fn steps(p: &mut Page_, at: impl IntoIterator<Item = u64>) -> usize {
    let start = p.now;
    let mut keys = at.into_iter().peekable();
    let mut last = 0;
    for ms in 0.. {
        p.now = start + Duration::from_millis(ms);
        let mut drawn = false;
        while keys.next_if_eq(&ms).is_some() && p.app.on_page() {
            p.app
                .handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE), p.now);
            (drawn, last) = (true, ms);
        }
        drawn |= p.app.left_due(p.now);
        if drawn {
            // Only when it is on the screen counts here, not what: drawing hundreds of pages takes a minute.
            p.app.page_shown(p.now);
        }
        if keys.peek().is_none() && ms > last + 1000 {
            break;
        }
    }
    match (p.app.on_page(), p.app.on_page() && p.page().open.is_some()) {
        (true, true) => 0,
        (true, false) => 1,
        _ => 2,
    }
}

/// When a keyboard sends a key that is held for two seconds: once, after `delay`, and then `every` so often.
/// Each comes up to `late` after its time.
fn held(delay: u64, every: u64, late: u64) -> Vec<u64> {
    let times = (0..).map(|i| delay + i * every).take_while(|t| *t < 2000);
    let times = times.enumerate();
    let all = times.map(|(i, t)| t + [0, late, late / 2][i % 3]);
    let mut all: Vec<u64> = [0].into_iter().chain(all).collect();
    all.sort_unstable();
    all
}

#[test]
fn held_down_at_the_repeat_settings_of_keyboards_it_is_one_step() {
    // macOS from its fastest to a slow delay, with its fastest and its usual repeat; Windows; X11; GNOME; KDE;
    // `xset r rate 200 50`.
    for (delay, every) in [
        (225, 30),
        (225, 90),
        (375, 30),
        (375, 90),
        (525, 90),
        (250, 33),
        (500, 33),
        (660, 40),
        (500, 30),
        (600, 40),
        (200, 20),
        (150, 30),
    ] {
        for late in [0, 15] {
            let mut p = Page_::open(&day(), (120, 60));
            let all = held(delay, every, late);
            assert_eq!(steps(&mut p, all), 1, "{delay} {every} {late}");
        }
    }
}

/// The slowest settings of macOS can't be told from taps: then each repeat is one, as it was before.
#[test]
fn a_keyboard_that_repeats_slowly_taps() {
    for (delay, every) in [(375, 180), (1020, 450), (1800, 1800)] {
        let mut p = Page_::open(&day(), (120, 60));
        assert_eq!(steps(&mut p, held(delay, every, 0)), 2, "{delay} {every}");
    }
}

/// No tap is lost, however fast or slow the second comes.
#[test]
fn two_taps_are_two_steps() {
    // 0: a slow connection brought both at once.
    for gap in (0..1000).step_by(10) {
        let mut p = Page_::open(&day(), (120, 60));
        assert_eq!(steps(&mut p, [0, gap]), 2, "{gap}");
    }
}

/// A quick second tap acts at once, a slower one a moment later.
#[test]
fn a_second_tap_is_not_late() {
    for (gap, late) in [
        (60, 0),
        (100, 0),
        (119, 0),
        (120, 125),
        (300, 125),
        (600, 125),
        (701, 0),
    ] {
        let mut p = Page_::open(&day(), (120, 60));
        p.quick(KeyCode::Left);
        p.app.page_shown(p.now);
        p.now += Duration::from_millis(gap);
        p.quick(KeyCode::Left);
        p.app.page_shown(p.now);
        assert_eq!(p.app.on_page(), late > 0, "{gap}");
        p.now += Duration::from_millis(late);
        assert_eq!(p.app.left_due(p.now), late > 0, "{gap}");
        assert!(!p.app.on_page(), "{gap}");
    }
}

/// Also after the key was held, and on the page just come back to.
#[test]
fn taps_after_a_held_key_count() {
    let mut p = Page_::open(&day(), (120, 60));
    let mut all = held(375, 30, 0);
    all.push(all.last().unwrap() + 180);
    assert_eq!(steps(&mut p, all), 2);
    let mut p = Page_::open(&day(), (120, 60));
    p.returns(&End::Returned);
    p.now += Duration::from_millis(150);
    assert_eq!(steps(&mut p, [0]), 1);
}

/// The next one comes before the view looked at the one that waits.
#[test]
fn a_tap_that_waited_is_not_lost_to_the_next() {
    for gap in [112, 200, 500, 900] {
        let mut p = Page_::open(&day(), (120, 60));
        p.returns(&End::Returned);
        for _ in 0..2 {
            p.quick(KeyCode::Left);
            p.app.page_shown(p.now);
            p.now += Duration::from_millis(gap);
        }
        p.app.left_due(p.now);
        assert!(!p.app.on_page(), "{gap}");
    }
}

/// Two taps are two steps also where the first has to wait, and with a third after them.
#[test]
fn fast_taps_are_not_taken_for_a_held_key() {
    for gap in (0..400).step_by(10) {
        let mut p = Page_::open(&day(), (80, 24));
        p.returns(&End::Returned);
        assert_eq!(
            steps(&mut p, [150, 150 + gap]),
            2,
            "out of a session, {gap}"
        );
        // The same, after the key was held there.
        let mut p = Page_::open(&day(), (80, 24));
        p.returns(&End::Returned);
        let mut all = held(375, 30, 0).split_off(1);
        let last = *all.last().unwrap();
        all.extend([last + 180, last + 180 + gap]);
        assert_eq!(steps(&mut p, all), 2, "after it was held, {gap}");
    }
    for first in (80..320).step_by(20) {
        for second in (80..320).step_by(20) {
            let mut p = Page_::open(&day(), (80, 24));
            let all = [0, first, first + second];
            assert_eq!(steps(&mut p, all), 2, "{first} {second}");
        }
    }
}

/// The first `←` is read late, by a view that was busy: what is left of the delay is no tap's.
#[test]
fn held_down_in_a_busy_view_it_is_one_step() {
    for busy in [0, 30, 60, 100] {
        let mut p = Page_::open(&day(), (120, 60));
        let all = held(225, 30, 0).into_iter().map(|t| t.max(busy) - busy);
        assert_eq!(steps(&mut p, all), 1, "{busy}");
    }
}

/// The session it would go back to, over a clicked link, is gone: it led here all the same.
#[test]
fn held_down_out_of_a_linked_session_it_stays_too() {
    let mut p = Page_::open(&day(), (120, 60));
    let s = p.app.snap.sessions[0].clone();
    p.app.follow(&s, &End::Returned, vec!["gone".into()]);
    assert_eq!(p.app.open_linked(p.now), Action::None);
    p.app.page_shown(p.now);
    assert_eq!(steps(&mut p, held(375, 30, 0).split_off(1)), 0);
}

/// Another key doesn't overtake a tap that waits: it is for what that leads to.
#[test]
fn a_key_after_a_tap_comes_after_it() {
    let mut p = Page_::open(&day(), (120, 60));
    p.quick(KeyCode::Left);
    p.app.page_shown(p.now);
    p.now += Duration::from_millis(300);
    p.quick(KeyCode::Left);
    assert!(p.app.on_page());
    p.quick(KeyCode::Char('a'));
    assert!(!p.app.on_page());
    assert_eq!(p.app.input.text, "a");
}

/// Another key between two makes the second a press of its own, and `esc` has no guard.
#[test]
fn only_left_itself_is_held_down() {
    let mut p = Page_::open(&day(), (120, 60));
    p.quick(KeyCode::Left);
    p.quick(KeyCode::Down);
    p.quick(KeyCode::Left);
    assert!(!p.app.on_page());
    let mut p = Page_::open(&day(), (120, 60));
    p.quick(KeyCode::Left);
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
    let mut p = Page_::open(&day(), (120, 60));
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
}

/// In text it moves with each repeat, as ever, also in words that a step back led to.
#[test]
fn in_text_it_moves_as_it_repeats() {
    let mut p = Page_::open(&day(), (120, 60));
    p.write("a wish");
    for _ in 0..3 {
        p.quick(KeyCode::Left);
    }
    assert_eq!(p.page().words.field.cursor, 3);
    for _ in 0..9 {
        p.quick(KeyCode::Left);
    }
    assert_eq!(p.page().words.field.cursor, 0);
    assert!(p.page().open.is_some());
}
