//! Each request once, where it belongs, whatever happens while the page is open.

use super::levels::{at, change};
use super::shots::{less, open};
use super::*;
use crate::fleet::proto::SessionBoard;

/// Requests as a server says they stand: `(number, state)`.
fn stands(l: &mut Value, all: &[(u64, Value)]) {
    for (n, s) in all {
        l["requests"][format!("R{n}")]["stands"] = s.clone();
    }
}

fn few() -> Value {
    let (mut l, _) = less(&[]);
    l["requests"] = json!({
        "R1": request("Coupons add up", &["planned"], "", 4 * DAY),
        "R2": request("Dark footer", &["planned"], "", 3 * DAY),
        "R3": request("Gift cards", &["planned"], "", 2 * DAY),
    });
    let works = json!({"state": "working"});
    stands(
        &mut l,
        &[(1, works.clone()), (2, works.clone()), (3, works)],
    );
    l
}

fn again(p: &mut Page_, l: &mut Value, rev: u64) {
    l["rev"] = json!(rev);
    p.come(l);
}

fn times(p: &mut Page_, text: &str) -> usize {
    p.screen().matches(text).count()
}

#[test]
fn what_begins_to_need_them_or_is_over_stands_once_and_at_once() {
    let mut l = few();
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Request(1));
    p.key(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Request(2));
    p.has("3 being worked on");
    // It asks: it stands with its question.
    l["questions"]["Q50"] = question("May coupons add up?", 0, &["Yes", "No"]);
    l["questions"]["Q50"]["request"] = json!(1);
    stands(&mut l, &[(1, json!({"state": "answer", "asks": ["Q50"]}))]);
    again(&mut p, &mut l, 6);
    p.has("1 to answer  ·  2 being worked on");
    assert_eq!(times(&mut p, "Coupons add up"), 0);
    assert_eq!(times(&mut p, "May coupons add up?"), 1);
    // That was answered elsewhere: it is worked on again.
    l["questions"]["Q50"]["answer"] = json!({"picked": 1, "at": NOW, "source": "pressed"});
    l["questions"]["Q50"]["taken_at"] = json!(NOW);
    stands(&mut l, &[(1, json!({"state": "working"}))]);
    again(&mut p, &mut l, 7);
    p.has("3 being worked on");
    assert_eq!(times(&mut p, "Coupons add up"), 1);
    // It is finished, and then closed.
    let press = json!({"title": "Coupons add up", "closes": true});
    stands(&mut l, &[(1, json!({"state": "close", "press": press}))]);
    again(&mut p, &mut l, 8);
    p.has("1 to close  ·  2 being worked on");
    p.has("Finished: fine to close?  1");
    l["requests"]["R1"]["closed_at"] = json!(NOW);
    stands(&mut l, &[(1, json!({"state": "closed"}))]);
    again(&mut p, &mut l, 9);
    p.has("▸ finished  1   Coupons add up");
    assert_eq!(times(&mut p, "Coupons add up"), 1);
}

#[test]
fn the_work_keeps_its_places_only_while_they_are_at_it() {
    let mut l = few();
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Request(1));
    p.key(KeyCode::Down);
    stands(&mut l, &[(3, json!({"state": "stuck"}))]);
    again(&mut p, &mut l, 6);
    p.has("3 being worked on");
    p.now += Duration::from_secs(21);
    p.has("1 stuck");
    p.has("2 being worked on");
    assert_eq!(p.page().at, Spot::Request(2));
}

#[test]
fn a_head_that_says_nothing_of_it_has_the_list_read_no_more() {
    let mut list = day();
    list["mark"] = json!("a");
    let mut p = Page_::open(&list, (104, 52));
    for _ in 0..3 {
        // As of an assistant that is off or being set up.
        p.app.lists.flying = false;
        let now = p.now;
        p.app.lists_came(Ok(heads(&json!({"lists": [day()]}))), now);
        p.now += EVERY;
        assert_eq!(p.app.lists_wanted(p.now), Some(Want::Heads));
    }
}

#[test]
fn the_row_over_the_chat_counts_all_that_the_page_counts() {
    let mut l = few();
    l["questions"]["Q50"] = question("May coupons add up?", 0, &["Yes", "No"]);
    l["changes"] = json!({"C1": change()});
    l["decisions"] = json!({"D9": {"what": "Delete the 340 test orders", "why": "none was paid",
        "areas": {"irreversible": "all"}, "at": NOW - HOUR,
        "not_before": crate::util::now_ms().max(NOW) + 23 * HOUR}});
    let press = json!({"title": "Dark footer", "closes": false});
    stands(&mut l, &[(2, json!({"state": "pass", "press": press}))]);
    let mut p = open(&l, less(&[]).1, (120, 60));
    p.has("4 to answer");
    let own = p.app.snap.sessions[0].clone();
    let chat = p.app.chat(&own).unwrap();
    let row = super::asked::row_text(&chat, 120);
    assert!(row.contains("4 to answer"), "{row}");
}

/// A press in the middle of the work isn't the one that closed it.
#[test]
fn what_the_assistant_closed_after_their_fine_is_said() {
    let mut l = few();
    l["about"]["left_at"] = json!(NOW - DAY);
    for (n, fine) in [(1, NOW - 9 * HOUR), (2, NOW - HOUR)] {
        let r = &mut l["requests"][format!("R{n}")];
        r["closed_at"] = json!(NOW - HOUR);
        r["fine"] = json!({"at": fine, "view": "me"});
        r["stands"] = json!({"state": "closed"});
    }
    let mut p = open(&l, less(&[]).1, (120, 60));
    p.has("▸ finished  1   Coupons add up");
    p.hasnt("Dark footer");
}

#[test]
fn a_look_that_has_passed_is_not_now() {
    let mut l = few();
    l["requests"]["R1"]["next"] = json!({"what": "the checks", "look": NOW - 3 * HOUR});
    let look = json!({"state": "waiting", "for": "the checks", "look": NOW - 3 * HOUR});
    stands(&mut l, &[(1, look)]);
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Request(1));
    let row = p.screen();
    let row = row.lines().find(|l| l.contains("Coupons")).unwrap();
    assert!(!row.contains("now"), "{row}");
    p.key(KeyCode::Enter);
    p.has("was due 3h ago");
    p.hasnt("looked at again");
}

#[test]
fn who_was_never_here_is_not_told_since_when() {
    let mut l = few();
    l["about"].as_object_mut().unwrap().remove("left_at");
    l["made_at"] = json!(NOW - 20 * DAY);
    l["requests"]["R1"]["closed_at"] = json!(NOW - HOUR);
    stands(&mut l, &[(1, json!({"state": "closed"}))]);
    let mut p = open(&l, less(&[]).1, (120, 60));
    p.has("▸ finished  1");
    p.has(" Since ");
    p.hasnt("Since you were here");
}

/// One from finding that has no row of its own doesn't take the cursor with it.
#[test]
fn a_found_request_leaves_the_cursor_on_a_row() {
    let mut l = few();
    l["about"]["left_at"] = json!(NOW - DAY);
    for (n, ago) in [(1, HOUR), (2, 9 * DAY)] {
        l["requests"][format!("R{n}")]["closed_at"] = json!(NOW - ago);
        stands(&mut l, &[(n, json!({"state": "closed"}))]);
    }
    let ways = [KeyCode::Esc, KeyCode::Enter].into_iter();
    for (back, (n, title)) in ways.flat_map(|b| [(b, (1, "Coupons")), (b, (2, "footer"))]) {
        let mut p = open(&l, less(&[]).1, (120, 60));
        p.ctrl('f');
        p.write(title);
        p.key(KeyCode::Down);
        p.key(KeyCode::Enter);
        assert_eq!(p.page().at, Spot::Request(n));
        p.has("closes it");
        p.key(back);
        assert!(p.page().open.is_none());
        p.has("❯▸");
        if n == 1 {
            assert_eq!(p.page().at, Spot::Fold(Fold::Finished));
        }
    }
}

#[test]
fn the_rule_says_once_that_the_question_goes_on() {
    let (mut l, f) = less(&["Q1"]);
    let options: Vec<Value> = (1..9)
        .map(|n| json!({"label": format!("Way {n}")}))
        .collect();
    l["questions"]["Q1"]["options"] = json!(options);
    let mut p = open(&l, f, (120, 12));
    let screen = p.screen();
    let rule = screen.lines().find(|l| l.contains("more of this question"));
    let rule = rule.unwrap_or_else(|| panic!("it all fits:\n{screen}"));
    assert!(!rule.contains("more for you"), "{screen}");
}

#[test]
fn in_a_small_window_the_rule_names_what_is_out_of_sight_and_never_nothing() {
    let mut l = few();
    for n in 4..40 {
        let mut r = request(&format!("Wish {n}"), &["planned"], "", DAY);
        r["stands"] = json!({"state": "working"});
        l["requests"][format!("R{n}")] = r;
    }
    let mut p = open(&l, less(&[]).1, (80, 24));
    p.has("↓ the assistant ──");
    // Only the rest of a part: then that is said.
    let rule = |p: &mut Page_| -> Option<String> {
        let screen = p.screen();
        let mut all = screen
            .lines()
            .filter(|l| l.starts_with('─') && l.contains("↓ "));
        all.next().map(str::to_owned)
    };
    let mut steps = 0;
    while let Some(says) = rule(&mut p) {
        let more = says.contains("more work") || says.contains("the assistant");
        assert!(more, "{says}");
        p.quick(KeyCode::Down);
        steps += 1;
        assert!(steps < 80, "{says}");
    }
    assert!(steps > 10);
    p.has("The assistant ──");
}

/// The cursor is on something that the screen shows.
fn on_a_row(p: &mut Page_) -> Spot {
    let screen = p.screen();
    let at = p.page().at.clone();
    let spots = p.page().view.spots.borrow();
    assert!(spots.iter().any(|(s, _)| *s == at), "{at:?}\n{screen}");
    drop(spots);
    at
}

/// Request 2 begins to ask, or is over.
fn goes(l: &mut Value, over: bool) {
    if over {
        l["requests"]["R2"]["closed_at"] = json!(NOW);
        stands(l, &[(2, json!({"state": "closed"}))]);
    } else {
        l["questions"]["Q50"] = question("Which dark?", 0, &["Yes", "No"]);
        l["questions"]["Q50"]["request"] = json!(2);
        stands(l, &[(2, json!({"state": "answer", "asks": ["Q50"]}))]);
    }
}

/// The row under the cursor goes: it is on the next one, also where a question or another is open.
#[test]
fn a_request_that_goes_from_under_the_cursor_leaves_it_on_the_next_row() {
    for over in [false, true] {
        for open_too in ["", "question", "request"] {
            let mut l = few();
            if open_too == "question" {
                l["questions"]["Q49"] = question("What now?", HOUR, &["Yes", "No"]);
            }
            let mut p = open(&l, less(&[]).1, (120, 60));
            if open_too == "request" {
                at(&mut p, Spot::Request(1));
                p.key(KeyCode::Enter);
            }
            at(&mut p, Spot::Request(2));
            let was = p.page().open.clone();
            assert_eq!(was.is_some(), !open_too.is_empty());
            goes(&mut l, over);
            again(&mut p, &mut l, 6);
            assert_eq!(on_a_row(&mut p), Spot::Request(3), "{over} {open_too}");
            assert_eq!(p.page().open, was);
        }
    }
}

/// Above the requests stands a yes that can be taken back: an `enter` is not to do that.
#[test]
fn the_cursor_never_goes_to_what_acts_by_itself() {
    let mut l = few();
    l["requests"].as_object_mut().unwrap().remove("R1");
    l["requests"].as_object_mut().unwrap().remove("R3");
    l["changes"] = json!({"C1": change()});
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Question(Key::Change(1)));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let back = |p: &Page_| {
        p.page()
            .view
            .spots
            .borrow()
            .iter()
            .any(|(s, _)| *s == Spot::Back(1))
    };
    p.screen();
    assert!(back(&p));
    at(&mut p, Spot::Request(2));
    let acts = |s: &Spot| !s.is_row();
    assert!(!p.page().view.trail.borrow().iter().any(acts));
    // Its question stands above: what had its place before is taking back the yes.
    goes(&mut l, false);
    again(&mut p, &mut l, 6);
    assert!(on_a_row(&mut p).is_row() && back(&p), "{:?}", p.page().at);
    p.key(KeyCode::Up);
    assert!(!p.app.lists.held.is_empty());
}

/// It went while they looked at something else.
#[test]
fn back_from_the_own_page_or_from_finding_the_cursor_is_on_a_row() {
    for way in ['x', 'f'] {
        let mut l = few();
        let mut p = open(&l, less(&[]).1, (120, 60));
        at(&mut p, Spot::Request(2));
        p.ctrl(way);
        goes(&mut l, true);
        again(&mut p, &mut l, 6);
        p.key(KeyCode::Esc);
        assert_eq!(on_a_row(&mut p), Spot::Request(3), "{way}");
    }
}

/// With a server of before, a session's prompt alone takes the request's row away.
#[test]
fn a_prompt_that_comes_with_the_sessions_leaves_the_cursor_on_a_row() {
    let (l, f) = less(&[]);
    let mut p = open(&l, f.clone(), (120, 60));
    at(&mut p, Spot::Request(9));
    assert_eq!(on_a_row(&mut p), Spot::Request(9));
    let id = l["requests"]["R9"]["who"][0]["id"].as_str().unwrap();
    let mut now = f;
    let s = now.sessions.iter_mut().find(|s| s.info.session_id == id);
    let s = &mut s.unwrap().info;
    (s.state, s.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    s.waiting_for = Some("permission prompt".into());
    p.app.set_snapshot(now);
    p.screen();
    assert_ne!(on_a_row(&mut p), Spot::Request(9));
}

/// How much there is to answer, as the page and the row over the chat both say.
fn counted(p: &mut Page_) -> usize {
    let own = p.app.snap.sessions[0].clone();
    let row = super::asked::row_text(&p.app.chat(&own).unwrap(), 120);
    let n = |text: &str| {
        let before = text.split(" to answer").next().filter(|b| *b != text)?;
        before
            .rsplit(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    };
    let (page, row) = (n(&p.screen()).unwrap_or(0), n(&row).unwrap_or(0));
    assert_eq!(page, row, "{}", p.screen());
    page
}

/// What a session asks in its text is the assistant's to answer, where it has one.
#[test]
fn a_question_in_its_text_is_the_owners_only_without_an_assistant() {
    let (l, f) = less(&[]);
    let id = l["requests"]["R9"]["who"][0]["id"].as_str().unwrap();
    let at_work = |own: bool| {
        let mut now = f.clone();
        let s = now.sessions.iter_mut().find(|s| s.info.session_id == id);
        let s = &mut s.unwrap().info;
        (s.state, s.detail) = (SessionState::Blocked, None);
        s.needs = Some("Shall I do the footer too?".into());
        s.alerts_with = own.then(Default::default);
        now
    };
    let mut p = open(&l, at_work(true), (120, 60));
    assert_eq!(counted(&mut p), 0);
    at(&mut p, Spot::Request(9));
    assert_eq!(on_a_row(&mut p), Spot::Request(9));
    let mut p = open(&l, at_work(false), (120, 60));
    assert_eq!(counted(&mut p), 1);
    p.has("Shall I do the footer too?");
}

/// Questions on a session's own board are theirs to answer, whatever it does meanwhile.
#[test]
fn a_question_on_the_board_of_a_session_stands_once() {
    let (l, f) = less(&[]);
    let id = l["requests"]["R9"]["who"][0]["id"].as_str().unwrap();
    let with = |live: bool| {
        let mut now = f.clone();
        let s = now.sessions.iter_mut().find(|s| s.info.session_id == id);
        s.unwrap().info.board = Some(SessionBoard {
            waiting: 2,
            asks: Some("Which blue for the button?".into()),
            live,
            ..SessionBoard::default()
        });
        now
    };
    let mut p = open(&l, with(true), (120, 60));
    assert_eq!(times(&mut p, "Which blue for the button?"), 1);
    assert_eq!(counted(&mut p), 1);
    // One that nobody keeps any more asks nothing.
    let mut p = open(&l, with(false), (120, 60));
    assert_eq!(times(&mut p, "Which blue for the button?"), 0);
    assert_eq!(counted(&mut p), 0);
}

/// The fold of what is queued goes with the last of it, and a drop with its request.
#[test]
fn other_rows_that_go_leave_the_cursor_on_one_too() {
    let mut l = few();
    stands(&mut l, &[(3, json!({"state": "queued"}))]);
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Fold(Fold::Queued));
    stands(&mut l, &[(3, json!({"state": "working"}))]);
    again(&mut p, &mut l, 6);
    on_a_row(&mut p);

    at(&mut p, Spot::Request(2));
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Drop(2));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().dropping, Some(2));
    goes(&mut l, true);
    again(&mut p, &mut l, 7);
    assert_eq!(
        (p.page().dropping, on_a_row(&mut p)),
        (None, Spot::Request(2))
    );
    p.key(KeyCode::Char('1'));
    assert!(!matches!(
        p.key(KeyCode::Enter),
        Action::Page(Do::Drop { .. })
    ));
}

/// Another view says meanwhile that they were here: not before this page was opened.
#[test]
fn since_when_stays_what_it_was_as_the_page_opened() {
    let mut l = few();
    l["about"].as_object_mut().unwrap().remove("left_at");
    l["requests"]["R1"]["closed_at"] = json!(NOW - HOUR);
    stands(&mut l, &[(1, json!({"state": "closed"}))]);
    let mut p = open(&l, less(&[]).1, (120, 60));
    l["about"]["left_at"] = json!(NOW);
    again(&mut p, &mut l, 6);
    p.has(" Since ");
    p.hasnt("Since you were here");
}

/// Behind the chat: read once for each change, also where it can't be read.
#[test]
fn behind_the_chat_a_list_is_read_once_for_each_change() {
    let head = |rev: u64, mark: Option<&str>| {
        let mut l = day();
        (l["rev"], l["mark"]) = (json!(rev), json!(mark));
        heads(&json!({"lists": [l]})).remove(0)
    };
    let broken = || {
        let mut l = day();
        (l["rev"], l["about"]) = (json!(6), json!("of a later pooltime"));
        Read::of(&l, NOW)
    };
    assert!(broken().is_err());
    let good = || {
        let mut l = day();
        (l["rev"], l["mark"]) = (json!(6), json!("b"));
        Read::of(&l, NOW)
    };
    for got in [broken(), good()] {
        let mut known = chat::Known {
            rev: 5,
            mark: Some("a".into()),
        };
        assert!(!known.is_behind(&head(5, Some("a"))));
        assert!(!known.is_behind(&head(5, None)));
        assert!(known.is_behind(&head(5, Some("b"))));
        let h = head(6, Some("b"));
        assert!(known.is_behind(&h));
        known.came(h, &got);
        assert!(!known.is_behind(&head(6, Some("b"))), "not again");
        assert!(known.is_behind(&head(6, Some("c"))));
        assert!(known.is_behind(&head(7, Some("b"))));
    }
}

/// A line of something that is open goes: the cursor stays with that, and words where they are written.
#[test]
fn a_line_that_goes_leaves_the_cursor_with_what_it_was_in() {
    // The way back to a yes is not there while that is on its way.
    let mut l = few();
    l["changes"] = json!({"C1": change()});
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Question(Key::Change(1)));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Back(1));
    p.now += Duration::from_secs(30);
    let now = p.now;
    assert_eq!(p.app.answers_due(now, false, false).len(), 1);
    assert_eq!(on_a_row(&mut p), Spot::Question(Key::Change(1)));

    // The end of a question that has room now.
    let (mut l, f) = less(&["Q1"]);
    l["questions"]["Q1"]["detail"] = json!("A long word on it. ".repeat(60));
    let mut p = open(&l, f, (80, 16));
    let all = Spot::All(Key::Asked(1));
    p.screen();
    let has = p.page().view.spots.borrow().iter().any(|(s, _)| *s == all);
    assert!(has, "{}", p.screen());
    at(&mut p, all);
    p.size = (200, 90);
    p.screen();
    assert_eq!(on_a_row(&mut p), Spot::Question(Key::Asked(1)));
}

#[test]
fn a_drop_that_is_over_takes_no_words_from_where_they_are_written() {
    let mut l = few();
    let mut p = open(&l, less(&[]).1, (120, 60));
    at(&mut p, Spot::Request(2));
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Drop(2));
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Tell(2));
    p.write("still needed bec");
    goes(&mut l, true);
    again(&mut p, &mut l, 6);
    p.write("ause");
    assert_eq!((p.page().dropping, &p.page().at), (None, &Spot::Tell(2)));
    assert_eq!(p.page().words.tell[&2].text, "still needed because");
    assert!(p.page().words.field.is_empty());
}

/// More room makes fewer pieces of a long proposal: they go on reading about where they were.
#[test]
fn another_window_begins_a_long_proposal_not_anew() {
    let (mut l, f) = less(&[]);
    let mut c = super::levels::rule_change();
    c["what"]["today"] = json!("It asks you about each of them. ".repeat(80));
    l["changes"] = json!({"C1": c});
    let mut p = open(&l, f, (90, 24));
    let key = Key::Change(1);
    at(&mut p, Spot::Question(key.clone()));
    p.key(KeyCode::Enter);
    let last = |p: &mut Page_| {
        p.screen();
        let spots = p.page().view.spots.borrow();
        let its = spots.iter().filter_map(|(s, _)| match s {
            Spot::Read(_, n) => Some(*n),
            _ => None,
        });
        its.max().expect("it is longer than the window")
    };
    let before = last(&mut p);
    at(&mut p, Spot::Read(key.clone(), before));
    p.size = (90, 30);
    let after = last(&mut p);
    assert!(after < before, "{after} {before}");
    assert_eq!(p.page().at, Spot::Read(key, after));
}

/// The cursor is on the next session by itself: what they pressed was for the one that is gone.
#[test]
fn no_key_for_a_session_that_is_gone_opens_the_next() {
    for key in [KeyCode::Enter, KeyCode::Right] {
        let (l, mut f) = less(&[]);
        let mut p = open(&l, f.clone(), (120, 60));
        p.ctrl('x');
        at(&mut p, Spot::Fold(Fold::Sessions));
        p.key(KeyCode::Enter);
        at(&mut p, Spot::Session("s-login".into()));
        f.sessions.retain(|s| s.info.session_id != "s-login");
        p.app.set_snapshot(f);
        p.screen();
        assert!(matches!(&p.page().at, Spot::Session(s) if s != "s-login"));
        assert_eq!(p.quick(key), Action::None);
        p.has("not opened: what was there is gone, press again");
        assert!(matches!(p.key(key), Action::Attach(_)));
    }
}
