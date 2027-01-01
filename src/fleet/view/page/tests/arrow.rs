//! `→` opens what is folded first, and only the next one goes into its session.

use super::asked::{able, at_dialog, at_prompts, colour, install, note, page_of};
use super::drawn::list;
use super::levels::{at, change, shop};
use super::shots::{less, open};
use super::*;

/// The session that `a` goes into.
#[track_caller]
fn into(a: Action) -> String {
    match a {
        Action::Attach(s) => s.info.session_id,
        a => panic!("it goes into no session: {a:?}"),
    }
}

impl Page_ {
    /// `→` on the folded row at `spot` opens it as `open`, and the next one goes into session `id`.
    #[track_caller]
    fn opens_then_goes(&mut self, spot: Spot, open: Open, id: &str) {
        at(self, spot);
        assert_ne!(self.page().open, Some(open.clone()));
        let says = self.says();
        assert!(says.contains("→ or enter opens it"), "{says}");
        assert!(!says.contains("→ opens"), "{says}");
        assert_eq!(self.key(KeyCode::Right), Action::None);
        assert_eq!(self.page().open, Some(open));
        assert_eq!(into(self.key(KeyCode::Right)), id);
    }
}

fn asked(n: u64) -> (Spot, Open) {
    let key = Key::Asked(n);
    (Spot::Question(key.clone()), Open::Question(key))
}

#[test]
fn a_question_opens_first() {
    let mut p = Page_::open(&day(), (120, 60));
    let (row, open) = asked(4);
    p.opens_then_goes(row, open, "s-clean orders");
    // Back from there it is as it was.
    p.has("1 Delete the 340 orders for good");
    assert!(p.says().contains("→ opens the session clean orders"));
}

#[test]
fn a_question_that_leads_to_no_session_only_opens() {
    let mut p = Page_::open(&day(), (120, 60));
    let (row, open) = asked(3);
    at(&mut p, row);
    assert!(p.says().starts_with("→ or enter opens it"));
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.page().open, Some(open.clone()));
    let was = p.screen();
    assert!(!p.says().contains('→'));
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!((p.page().open.clone(), p.screen()), (Some(open), was));
}

/// What a session asks in a dialog, for a permission, or in a way the page can't show.
#[test]
fn what_a_session_waits_for_opens_first() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    at_prompts(&mut f, "images", &["p1"]);
    let login = f.sessions.iter_mut().find(|s| s.info.job_id == "login");
    let login = &mut login.unwrap().info;
    (login.state, login.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    login.needs = Some("answer: Keep the old form?".into());
    for (key, id) in [
        (Key::Dialog("s-sale".into(), "d1".into()), "s-sale"),
        (Key::Prompt("s-images".into(), "p1".into()), "s-images"),
        (Key::Session("s-login".into()), "s-login"),
    ] {
        // Nothing is open, and then another one.
        for other in [false, true] {
            let mut p = page_of(f.clone(), (120, 60));
            p.quick(KeyCode::Esc);
            if other {
                let keys: Vec<Key> = p.page().rows.iter().map(|r| r.key.clone()).collect();
                let first = keys.into_iter().find(|k| *k != key).unwrap();
                at(&mut p, Spot::Question(first));
                p.key(KeyCode::Enter);
            }
            let row = Spot::Question(key.clone());
            p.opens_then_goes(row, Open::Question(key.clone()), id);
        }
    }
}

/// It opens a prompt as `enter` does: with nothing picked.
#[test]
fn an_opened_prompt_has_nothing_picked() {
    let mut f = able();
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = page_of(f, (104, 52));
    p.read_prompt(install("p1"));
    let key = Key::Prompt("s-images".into(), "p1".into());
    p.key(KeyCode::Esc);
    at(&mut p, Spot::Question(key.clone()));
    p.key(KeyCode::Right);
    // It is read anew.
    p.read_prompt(install("p1"));
    p.has("npm install sharp");
    assert_eq!(p.page().at, Spot::Question(key.clone()));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    // On an empty Deny it goes there; in words for it, it moves in those.
    p.key(KeyCode::Down);
    p.key(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Choice(key.clone(), 2));
    assert_eq!(into(p.key(KeyCode::Right)), "s-images");
    p.write("no");
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.page().words.own[&key].text, "no");
}

#[test]
fn what_it_proposes_opens_first() {
    let mut l = shop(&["Q2"]);
    l["changes"]["C1"] = change();
    let mut p = open(&l, less(&["Q2"]).1, (120, 60));
    p.quick(KeyCode::Esc);
    let key = Key::Change(1);
    at(&mut p, Spot::Question(key.clone()));
    assert!(p.says().starts_with("→ or enter to see what would change"));
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.page().open, Some(Open::Question(key)));
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn a_request_opens_first() {
    let mut p = list((140, 60));
    p.key(KeyCode::Esc);
    p.opens_then_goes(Spot::Request(1), Open::Request(1), "s-coupons");
    p.has("→ Open its session, coupons");
    // One that nobody is on, and one that is finished.
    let n = waiting(&p);
    at(&mut p, Spot::Request(n));
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.page().open, Some(Open::Request(n)));
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.page().open, Some(Open::Request(n)), "it doesn't close");
    at(&mut p, Spot::Request(20));
    let says = p.says();
    assert!(says.contains("1 fine, close it"), "{says}");
    assert!(says.contains("→ or enter opens it"), "{says}");
    p.key(KeyCode::Right);
    assert_eq!(p.page().open, Some(Open::Request(20)));
    p.has("Fine, close it");
}

/// A request on the list that no session is on.
fn waiting(p: &Page_) -> u64 {
    let all = &p.page().read.as_ref().unwrap().whole.requests;
    let none = |r: &&crate::fleet::list::Request| r.who.is_empty() && r.title == "Dark footer";
    *all.iter().find(|(_, r)| none(r)).unwrap().0
}

/// What was found opens too, a part with the request that it is of.
#[test]
fn what_was_found_opens_first() {
    let mut p = Page_::open(&day(), (120, 60));
    p.ctrl('f');
    let part = {
        let all = &p.page().read.as_ref().unwrap().whole.requests;
        *all.iter().find(|(_, r)| r.parent == Some(8)).unwrap().0
    };
    at(&mut p, Spot::Request(part));
    p.key(KeyCode::Right);
    assert!(p.page().find.is_none());
    assert_eq!(p.page().open, Some(Open::Request(8)));
}

/// Held down it opens and stays there, however long; the next press goes in.
#[test]
fn held_down_it_only_opens() {
    let (question, open) = asked(4);
    let prompt = Key::Session("s-images".into());
    for (row, open) in [
        (question, open),
        (Spot::Question(prompt.clone()), Open::Question(prompt)),
        (Spot::Request(8), Open::Request(8)),
    ] {
        let mut p = Page_::open(&day(), (120, 60));
        at(&mut p, row);
        assert_eq!(p.key(KeyCode::Right), Action::None);
        // A keyboard waits before it repeats, and then is fast.
        p.now += Duration::from_millis(500);
        for _ in 0..60 {
            assert_eq!(p.quick(KeyCode::Right), Action::None);
            p.now += Duration::from_millis(33);
        }
        assert_eq!(p.page().open, Some(open));
        p.now += HELD_DOWN;
        assert!(matches!(p.quick(KeyCode::Right), Action::Attach(_)));
    }
    // After another key it is no repeat.
    let mut p = Page_::open(&day(), (120, 60));
    at(&mut p, asked(4).0);
    p.key(KeyCode::Right);
    p.quick(KeyCode::Down);
    assert_eq!(into(p.quick(KeyCode::Right)), "s-clean orders");
    // Nor does it make an `enter` one.
    let mut p = Page_::open(&day(), (120, 60));
    at(&mut p, Spot::Request(8));
    p.key(KeyCode::Right);
    p.quick(KeyCode::Enter);
    assert_eq!(p.page().open, None);
}

/// What is typed moves the cursor in the text, and outlives a look into the session.
#[test]
fn a_begun_answer_is_still_there_after_the_session() {
    let mut p = Page_::open(&day(), (120, 60));
    at(&mut p, asked(4).0);
    p.key(KeyCode::Right);
    p.key(KeyCode::Char('3'));
    p.write("only those of may");
    let own = Spot::Choice(Key::Asked(4), 3);
    assert_eq!(p.page().at, own);
    p.key(KeyCode::Left);
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.key(KeyCode::Right), Action::None);
    // From the row of the question it goes in.
    at(&mut p, asked(4).0);
    assert_eq!(into(p.key(KeyCode::Right)), "s-clean orders");
    back(&mut p);
    assert_eq!(p.page().open, Some(asked(4).1));
    p.has("only those of may");
    // Words in the field are text too, also on a folded row.
    at(&mut p, asked(5).0);
    p.write("a wish");
    assert_eq!(p.key(KeyCode::Right), Action::None);
    assert_eq!(p.page().open, Some(asked(4).1));
    assert_eq!(p.page().words.field.text, "a wish");
}

/// As the view's loop does it once a session was left.
fn back(p: &mut Page_) {
    crate::fleet::view::away(&mut p.app, |_| ());
    p.now += Duration::from_secs(60);
    p.screen();
}

#[test]
fn what_was_picked_is_still_there_after_the_session() {
    // One of several choices, with the number still in hand.
    let mut p = Page_::open(&day(), (120, 60));
    p.key(KeyCode::Char('2'));
    let picked = Spot::Choice(Key::Asked(1), 2);
    assert_eq!(into(p.key(KeyCode::Right)), "s-cart");
    back(&mut p);
    assert_eq!(p.page().at, picked);
    p.key(KeyCode::Enter);
    assert_eq!(p.app.lists.held[0].picked, Some(2));
    // Ticks, in a dialog with a first answer given.
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![colour(), note()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    assert_eq!(into(p.key(KeyCode::Right)), "s-sale");
    back(&mut p);
    p.has("2 ☑ The right total");
    p.has("✓ Which colour for the sale banner?  Red");
}

/// What they answered has nothing to open: there `→` goes in, and takes nothing back as `enter` does.
#[test]
fn it_takes_no_answer_back() {
    let mut p = Page_::open(&day(), (120, 60));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().at, asked(1).0);
    assert_eq!(into(p.key(KeyCode::Right)), "s-cart");
    assert_eq!(p.app.lists.held.len(), 1);
    assert_ne!(p.page().open, Some(asked(1).1));
    // Nor a close.
    let mut p = list((140, 60));
    p.key(KeyCode::Esc);
    at(&mut p, Spot::Request(20));
    assert!(matches!(
        p.key(KeyCode::Char('1')),
        Action::Page(Do::Press(_))
    ));
    let a = p.key(KeyCode::Right);
    assert!(matches!(a, Action::None | Action::Attach(_)), "{a:?}");
    p.has("closing…");
    assert!(p.page().words.fine.contains_key(&20));
}

/// The line says what `→` does next, in fewer words where there is less room. Where not even those fit,
/// as here in the smallest window, only the closed row says it.
#[test]
fn the_bottom_line_says_what_it_does_next() {
    for (size, opened) in [
        ((140, 40), Some("→ opens the session clean orders")),
        ((120, 30), Some("→ opens the session clean orders")),
        ((100, 30), Some("→ its session")),
        ((80, 24), Some("→ its session")),
        ((50, 16), None),
    ] {
        let mut p = Page_::open(&day(), size);
        let folded = "→ or enter opens it";
        at(&mut p, asked(4).0);
        assert!(p.says().starts_with(folded), "{size:?} {}", p.says());
        p.key(KeyCode::Right);
        let says = p.says();
        match opened {
            Some(opened) => assert!(says.contains(opened), "{size:?} {says}"),
            None => assert!(!says.contains('→'), "{size:?} {says}"),
        }
        assert!(!says.contains("opens it"), "{size:?} {says}");
        at(&mut p, Spot::Request(8));
        assert!(p.says().starts_with(folded), "{size:?} {}", p.says());
    }
}

/// A terminal that is slow to take what opened: the keys that waited meanwhile are still the same press.
#[test]
fn held_down_in_a_slow_terminal_it_only_opens() {
    let mut p = Page_::open(&day(), (120, 60));
    at(&mut p, Spot::Request(8));
    for _ in 0..3 {
        assert_eq!(p.quick(KeyCode::Right), Action::None);
        p.now += 2 * HELD_DOWN;
        p.app.page_shown(p.now);
    }
    // Frames go on without a key, and don't put it off.
    for _ in 0..8 {
        p.now += Duration::from_millis(100);
        p.app.page_shown(p.now);
    }
    assert_eq!(into(p.quick(KeyCode::Right)), "s-coupons");
}

/// The `→` that opened the page, still held down when its first question opens by itself.
#[test]
fn held_down_from_the_session_list_it_stays_on_the_page() {
    for peek in [false, true] {
        let mut p = Page_::open(&day(), (120, 60));
        p.app.lists.page = None;
        let own = p.app.snap.sessions[0].info.session_id.clone();
        p.app
            .select(&crate::fleet::view::model::RowId::session(&own));
        p.screen();
        if peek {
            p.key(KeyCode::Char(' '));
            assert!(p.app.peek);
        }
        assert_eq!(p.key(KeyCode::Right), Action::None);
        assert!(p.app.on_page());
        p.now += Duration::from_millis(300);
        assert_eq!(p.quick(KeyCode::Right), Action::None);
        p.come(&day());
        assert_eq!(p.page().open, Some(asked(1).1));
        p.now += Duration::from_millis(500);
        assert_eq!(p.quick(KeyCode::Right), Action::None, "peek: {peek}");
        p.now += HELD_DOWN;
        assert_eq!(into(p.quick(KeyCode::Right)), "s-cart");
    }
}
