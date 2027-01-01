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
            self.now += Duration::from_millis(33);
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
        p.quick(KeyCode::Left);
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
