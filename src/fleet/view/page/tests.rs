//! The page with the made-up shop of the approved pictures: its screens as text, and its keys.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;
use serde_json::{json, Value};

mod arrow;
mod asked;
mod at_once;
mod back;
mod behind;
mod drawn;
mod jump;
mod leaves;
mod levels;
mod links;
mod paste;
mod press;
mod scripts;
pub(in crate::fleet::view) mod setup;
pub(in crate::fleet::view) mod shots;
mod stands;
mod web;
mod whole;

use super::*;
use crate::fleet::proto::{MachineInfo, SessionInfo, SessionState, SessionStatus, Snapshot};
use crate::fleet::view::ui::render;

const NOW: u64 = 1_800_000_000_000;
const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

fn session(name: &str, state: SessionState, says: &str) -> FleetSession {
    FleetSession {
        machine: "mini-1".into(),
        info: SessionInfo {
            session_id: format!("s-{name}"),
            job_id: name.replace(' ', "-"),
            name: format!("Shop: {name}"),
            profile: Some("claude".into()),
            project: "o/shop".into(),
            state,
            status: (state == SessionState::Working).then_some(SessionStatus::Busy),
            started_at: Some(NOW - 2 * HOUR),
            detail: Some(says.into()),
            ..SessionInfo::default()
        },
        offline_since: None,
        placement: None,
    }
}

fn fleet() -> Snapshot {
    let work = SessionState::Working;
    let mut images = session("images", SessionState::Blocked, "");
    images.info.status = Some(SessionStatus::Waiting);
    images.info.waiting_for = Some("permission prompt".into());
    images.info.started_at = Some(NOW - 40 * MINUTE);
    let sessions = vec![
        session("assistant", work, "sorting"),
        session("cart", work, "waits for your answer"),
        session("clean orders", work, "waits for your answer"),
        images,
        session("login", work, "tests are running"),
        session("sale", work, "waits for your answer"),
        session("coupons", work, "tests are running"),
        session("refund", work, "writing the mail"),
        session("address", SessionState::Done, "the review is in"),
    ];
    let machine = json!({
        "name": "mini-1", "host": "mini-1", "user": "me", "online": true, "repos": [],
        "load": {}, "capabilities": [],
    });
    let machine: MachineInfo = serde_json::from_value(machine).unwrap();
    Snapshot {
        machines: vec![machine],
        sessions,
        server_capabilities: vec!["lists".into()],
        ..Snapshot::default()
    }
}

/// A request; `at` is what passed, `line` what is said of it and `ago` since when.
fn request(title: &str, passed: &[&str], line: &str, ago: u64) -> Value {
    let one = |s: &&str| {
        let by = if s.starts_with("your") {
            "owner"
        } else {
            "check"
        };
        (
            s.to_string(),
            json!({"by": by, "proof": "x", "at": NOW - 2 * DAY}),
        )
    };
    let passed: serde_json::Map<_, _> = passed.iter().map(one).collect();
    json!({
        "title": title, "words": title.to_lowercase(), "asked_at": NOW - ago, "line": line,
        "line_at": NOW - ago, "passed": passed, "from": 1,
    })
}

fn on(mut r: Value, who: &str) -> Value {
    r["who"] = json!([{"id": format!("s-{who}"), "name": format!("Shop: {who}")}]);
    r["begun_at"] = json!(NOW - DAY);
    r
}

fn next(mut r: Value, what: &str, look: u64) -> Value {
    r["begun_at"] = json!(NOW - DAY);
    r["next"] = json!({"what": what, "look": look});
    r
}

fn question(text: &str, ago: u64, options: &[&str]) -> Value {
    let options: Vec<_> = options.iter().map(|l| json!({"label": l})).collect();
    json!({"text": text, "at": NOW - ago, "kind": "look", "options": options})
}

/// Put the cursor on `spot`.
fn at_spot(p: &mut Page_, spot: Spot) {
    p.app.lists.page.as_mut().unwrap().at = spot;
    p.screen();
}

/// The day of the pictures: 8 questions (7 on the list, one of a session's) and 25 requests.
pub(super) fn day() -> Value {
    let soon = NOW + HOUR;
    let build = &["planned"][..];
    let review = &["planned", "building"][..];
    let merged = &["planned", "building", "in review"][..];
    let mut requests = vec![
        on(
            request(
                "Delivery day in the cart",
                build,
                "the line is built",
                3 * HOUR,
            ),
            "cart",
        ),
        on(
            request("Empty cart", build, "two lines are drawn", 2 * HOUR),
            "cart",
        ),
        on(
            request("Old test orders", build, "counted", HOUR),
            "clean orders",
        ),
        on(request("New login", build, "planned", 31 * MINUTE), "login"),
        on(request("Sale price", build, "drawn", 5 * MINUTE), "sale"),
        next(
            request("Search by colour", build, "", 6 * HOUR),
            "its session ended in the night, a new one starts now",
            NOW - HOUR,
        ),
        next(
            request("Slow product images", build, "", 5 * HOUR),
            "the tests failed 3 times, a second session looks at it",
            NOW - HOUR,
        ),
        on(
            request("Coupons can be combined", build, "3 of 5 parts done", DAY),
            "coupons",
        ),
        on(
            request(
                "Refund without a call",
                build,
                "the form is done, the mail is left",
                9 * HOUR,
            ),
            "refund",
        ),
        next(
            request(
                "Login with a code by mail",
                build,
                "tests are running",
                4 * HOUR,
            ),
            "x",
            soon,
        ),
        next(
            request("Sort by delivery time", build, "started", 25 * MINUTE),
            "x",
            soon,
        ),
        next(
            request("Sizes in a table", build, "started", 12 * MINUTE),
            "x",
            soon,
        ),
        next(
            request(
                "Address step",
                review,
                "2nd review, one remark left",
                2 * HOUR,
            ),
            "x",
            soon,
        ),
        next(
            request(
                "Cart remembers you",
                review,
                "#241, waits for its checks",
                HOUR,
            ),
            "x",
            soon,
        ),
        next(
            request(
                "Fewer steps to pay",
                review,
                "#238, waits for its checks",
                HOUR,
            ),
            "x",
            soon,
        ),
        next(
            request(
                "Order mails go out twice",
                merged,
                "#236, merged: a fix",
                3 * HOUR,
            ),
            "x",
            soon,
        ),
        next(
            request(
                "Wrong total with 2 coupons",
                merged,
                "#233, you said yes",
                DAY,
            ),
            "x",
            soon,
        ),
    ];
    requests[7]["words"] =
        json!("people should be able to use two coupons at once, but never below zero");
    requests[7]["links"] = json!(["https://github.com/o/shop/pull/229"]);
    let later = [
        "Gift wrapping",
        "Shop in French",
        "Bigger pictures on phones",
        "Reviews with photos",
        "Pay by invoice",
        "Wish list",
        "Stock on each page",
        "Print the receipt",
    ];
    for (i, t) in later.iter().enumerate() {
        requests.push(request(t, &[], "", 4 * DAY - i as u64 * HOUR));
    }
    for (t, ago) in [
        ("Postcode check", 3 * HOUR),
        ("Faster search", 2 * HOUR),
        ("Old thing", 9 * DAY),
    ] {
        let mut r = request(t, merged, "", 10 * DAY);
        r["closed_at"] = json!(NOW - ago);
        r["note"] = json!("out, checked in the shop");
        requests.push(r);
    }
    for t in [
        "A slow query",
        "Two unused images",
        "An old library",
        "A typo in the footer",
    ] {
        let mut r = request(t, &[], "", DAY);
        r["own"] = json!("seen in the logs");
        r["from"] = json!(null);
        requests.push(r);
    }
    let mut parts = Vec::new();
    for (t, done) in [
        ("two fields", true),
        ("the sum", true),
        ("never below zero", true),
        ("mail", false),
        ("refund", false),
    ] {
        let mut p = request(t, &["planned"], "", DAY);
        p["parent"] = json!(8);
        if done {
            p["closed_at"] = json!(NOW - HOUR);
        }
        parts.push(p);
    }
    requests.extend(parts);

    let mut cart = question(
        "Show the delivery day in the cart like this?",
        3 * HOUR,
        &["Yes", "Yes, but only on phones", "No, leave it as it is"],
    );
    cart["detail"] =
        json!("Today the cart says “2 to 4 days”. 9 customers asked for the day last month.");
    cart["pictures"] = json!([{"path": "/w/today.png", "caption": "today"}, {"path": "/w/new.png", "caption": "new"}]);
    (cart["pick"], cart["why"]) = (
        json!(1),
        json!("you wanted less to read, and this is one line"),
    );
    cart["request"] = json!(1);
    let mut line = question(
        "Which line for the empty cart?",
        2 * HOUR,
        &["Your cart is empty", "Nothing in here yet"],
    );
    line["detail"] = json!("It stands above the button that leads back to the shop.");
    (line["pick"], line["why"]) = (json!(2), json!("closer to how the shop talks elsewhere"));
    line["request"] = json!(2);
    let mut orders = question(
        "Delete the 340 test orders from last spring?",
        HOUR,
        &[
            "Delete the 340 orders for good",
            "Keep them, and leave them out of the sales figures",
        ],
    );
    orders["detail"] = json!("All have the mail address of the test account. None was paid. They distort the sales figures.");
    (orders["for_good"], orders["request"]) = (json!(true), json!(3));
    let mut login = question(
        "Can people still buy without an account when the login changes?",
        31 * MINUTE,
        &["Yes", "No"],
    );
    login["request"] = json!(4);
    let mut sale = question(
        "Show the old price beside the sale price?",
        5 * MINUTE,
        &["Yes", "No"],
    );
    sale["request"] = json!(5);
    let questions = [
        cart,
        line,
        question(
            "Release now? 2 fixes, both checked",
            HOUR,
            &["Yes", "Not yet"],
        ),
        orders,
        login,
        question(
            "Pay for the address service? About 12 € a month",
            20 * MINUTE,
            &["Yes", "No"],
        ),
        sale,
    ];
    let numbered = |letter: char, all: &[Value]| -> Value {
        let one = |(i, v): (usize, &Value)| (format!("{letter}{}", i + 1), v.clone());
        Value::Object(all.iter().enumerate().map(one).collect())
    };
    let old = json!({"text": "all of it", "at": NOW - 10 * DAY, "source": "typed"});
    json!({
        "id": "l1", "profile": "claude", "project": "o/shop", "machine": "mini-1", "rev": 5,
        "made_at": NOW - 30 * DAY, "now": NOW,
        "about": {
            "title": "shop", "assistant": "s-assistant", "running": "on", "left_at": NOW - 14 * HOUR,
            "stages": [
                {"name": "planned", "group": "waiting"},
                {"name": "building", "group": "moving"},
                {"name": "in review", "group": "moving"},
                {"name": "merged, goes out with the next release", "group": "done"},
            ],
        },
        "messages": {"M1": old},
        "requests": numbered('R', &requests),
        "questions": numbered('Q', &questions),
    })
}

struct Page_ {
    app: App,
    now: Instant,
    size: (u16, u16),
}

impl Page_ {
    /// The page of `list`, just opened in a window of `size`.
    fn open(list: &Value, size: (u16, u16)) -> Page_ {
        let mut app = App::new(None);
        app.connected = true;
        app.set_snapshot(fleet());
        app.lists_came(Ok(heads(&json!({"lists": [list]}))), Instant::now());
        let own = app.snap.sessions[0].clone();
        assert!(app.open_page(&own));
        let mut p = Page_ {
            app,
            now: Instant::now(),
            size,
        };
        p.screen();
        p.come(list);
        p
    }

    fn come(&mut self, list: &Value) {
        let read = Read::of(list, NOW);
        self.app.list_came("l1", read, self.now);
        self.screen();
    }

    /// A frame, as the view's loop draws it.
    fn buffer(&mut self) -> Buffer {
        let b = self.drawn();
        match self.app.land(self.now) {
            true => self.drawn(),
            false => b,
        }
    }

    fn drawn(&mut self) -> Buffer {
        let mut term = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        term.draw(|f| {
            render(f, &self.app, self.now, NOW);
        })
        .unwrap();
        term.backend().buffer().clone()
    }

    fn screen(&mut self) -> String {
        let buf = self.buffer();
        let (w, h) = self.size;
        let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
        let rows: Vec<String> = (0..h).map(|y| row(y).trim_end().to_owned()).collect();
        rows.join("\n")
    }

    /// Press `code` a while after the last key, and draw.
    fn key(&mut self, code: KeyCode) -> Action {
        self.app.page_shown(self.now);
        self.now += Duration::from_secs(2);
        self.quick(code)
    }

    fn quick(&mut self, code: KeyCode) -> Action {
        let a = self
            .app
            .handle_key(KeyEvent::new(code, KeyModifiers::NONE), self.now);
        self.screen();
        a
    }

    fn ctrl(&mut self, c: char) -> Action {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        let a = self.app.handle_key(key, self.now);
        self.screen();
        a
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            assert_eq!(self.quick(KeyCode::Char(c)), Action::None);
        }
    }

    fn page(&self) -> &Page {
        self.app.lists.page.as_ref().unwrap()
    }

    fn page_mut(&mut self) -> &mut Page {
        self.app.lists.page.as_mut().unwrap()
    }

    /// The bottom line.
    fn says(&mut self) -> String {
        self.screen().lines().last().unwrap().trim().to_owned()
    }

    fn has(&mut self, text: &str) {
        let s = self.screen();
        assert!(s.contains(text), "{text:?} is not in\n{s}");
    }

    fn hasnt(&mut self, text: &str) {
        let s = self.screen();
        assert!(!s.contains(text), "{text:?} is in\n{s}");
    }
}

/// Its rows, without the blank ones at the end.
fn lines(text: &str) -> Vec<String> {
    text.trim_matches('\n')
        .lines()
        .map(|l| l.trim_end().to_owned())
        .collect()
}

#[test]
fn in_a_small_window_the_open_question_is_whole() {
    let want = r#"
shop                 8 to answer · 3 stuck · 1 worked on · 8 waiting · 12 queued

 Needs you ──────────────────────────────────────────────── who asks · since ──
 ? Show the delivery day in the cart like this?                       cart    3h
   Today the cart says “2 to 4 days”. 9 customers asked for the day last month.
 ❯ ▣ See 2 pictures: today, new   in your browser
   1 Yes  ✦ the assistant's pick: you wanted less to read, and this is one line
   2 Yes, but only on phones
   3 No, leave it as it is
   4 ✎ In my own words
 ? Which line for the empty cart?                                     cart    2h
 ? Release now? 2 fixes, both checked                        the assistant    1h
 ? Delete the 340 test orders from last spring?               clean orders    1h
 ? images wants your permission                                     images   40m
 ? Can people still buy without an account when the login changes?   login   31m
 ? Pay for the address service? About 12 € a month           the assistant   20m
 ? Show the old price beside the sale price?                          sale    5m
 Since you were here (yesterday 11:00) ────────────────────────────────────────
 ▸ finished  2   Faster search · Postcode check                           2h ago

────────────────────────────────────────────────────── ↓ work · the assistant ──
❯ a wish, an idea or a question for the assistant
────────────────────────────────────────────────────────────────────────────────
  enter: pictures · 1–4, enter: answer · tab: chat                 esc folds it"#;
    // When they were here is in the time zone of whoever runs this.
    let name = " Since you were here ";
    let timeless = |text: &str| -> Vec<String> {
        let all = lines(text).into_iter();
        let cut = all.map(|l| if l.starts_with(name) { name.into() } else { l });
        cut.collect()
    };
    let mut p = Page_::open(&day(), (80, 24));
    let got = p.screen();
    assert_eq!(timeless(&got), timeless(want), "\n{got}");

    let want = r#"
shop           8 to answer · 3 stuck · 1 worked on

 Needs you ───────────────────────────── since ──
 ? Show the delivery day in the cart like       3h
   this?
   Today the cart says “2 to 4 days”. 9 customers
   asked for the day last month.
 ❯ ▣ See 2 pictures: today, new   in your browser
   1 Yes  ✦ its pick
   2 Yes, but only on phones
   3 No, leave it as it is
   4 ✎ In my own words
 ▸ 7 more questions
── ↓ since you were here · work · the assistant ──
❯ a wish, an idea or a question
  enter: pictures                    esc folds it"#;
    let got = Page_::open(&day(), (50, 16)).screen();
    assert_eq!(lines(&got), lines(want), "\n{got}");
}

/// `enter` alone never answers, and an answer waits 5 seconds in which it can be changed.
#[test]
fn a_number_and_enter_answer_and_the_next_question_opens() {
    let mut p = Page_::open(&day(), (104, 52));
    // Its pictures open with the question, which can be answered there too.
    assert!(matches!(p.key(KeyCode::Enter), Action::Answer(_)));
    assert!(p.app.lists.held.is_empty());
    p.key(KeyCode::Char('1'));
    p.has(" ❯ 1 Yes");
    assert!(p
        .says()
        .starts_with("enter to answer: Yes · → opens the session cart"));
    p.quick(KeyCode::Enter);
    p.has("7 to answer");
    p.has("✓ Show the delivery day in the cart like this?  Yes");
    p.has("on its way");
    // The cursor stays on it, not on a choice of the next one.
    assert_eq!(p.page().at, Spot::Question(Key::Asked(1)));
    assert!(p
        .says()
        .starts_with("enter changes it, until it is read · ↓ next"));
    p.has("It stands above the button");

    // Straight after it came up, `enter` was meant for the one before.
    p.quick(KeyCode::Char('1'));
    p.quick(KeyCode::Enter);
    p.has("not sent: enter again");
    assert_eq!(p.app.lists.held.len(), 1);

    // Back to the first: nothing goes, and it is open again.
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Up);
    assert!(p
        .says()
        .starts_with("enter changes your answer, until the assistant has read it"));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.has("8 to answer");
    p.key(KeyCode::Char('3'));
    p.quick(KeyCode::Enter);
    let t = p.now;
    let sent = p.app.answers_due(t, false, false);
    assert_eq!(sent.len(), 1);
    assert_eq!((&sent[0].key, sent[0].picked), (&Key::Asked(1), Some(3)));
    assert_eq!(
        sent[0].shown["text"],
        "Show the delivery day in the cart like this?"
    );
    assert!(p.app.answers_due(t, true, true).is_empty(), "once");
    p.app.answer_sent(&sent[0], Ok(6), t);
    // Until the list says so itself.
    p.come(&day());
    p.has("✓ Show the delivery day");
    let mut now = day();
    now["rev"] = json!(6);
    now["questions"]["Q1"]["answer"] = json!({"picked": 3, "at": NOW, "source": "pressed"});
    p.come(&now);
    assert!(p.app.lists.held.is_empty());
    p.has("✓ Show the delivery day in the cart like this?  ");
    p.has("sent to the assistant · not read yet\n   No, leave it as it is");
}

#[test]
fn an_answer_that_can_not_be_handed_over_is_kept_and_one_that_is_refused_is_open_again() {
    let refused = |status: u16| -> anyhow::Error {
        retry::Refused {
            status: reqwest::StatusCode::from_u16(status).unwrap(),
            retry_after: None,
            message: "the question isn't just what you were shown".into(),
            code: None,
        }
        .into()
    };
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("only on sundays");
    assert_eq!(
        p.says().split(" · ").next(),
        Some("enter to answer cart with this")
    );
    p.key(KeyCode::Enter);
    let sent = p.app.answers_due(p.now, false, false).remove(0);
    assert_eq!(sent.words.as_deref(), Some("only on sundays"));
    p.app.answer_sent(&sent, Err(refused(502)), p.now);
    p.has("waits for the server");
    let again = p.app.answers_due(p.now + AGAIN, false, false).remove(0);
    assert_eq!(again.words, sent.words);
    p.app.answer_sent(&again, Err(refused(409)), p.now);
    p.has("8 to answer");
    p.has("Your answer was not taken: the question isn't just what you were shown.");
    // What they wrote is still there.
    p.key(KeyCode::Up);
    p.key(KeyCode::Enter);
    p.has("4 ✎ only on sundays");
}

/// Words that only a taken-over list's files say are the owner's are not shown as if they were seen.
#[test]
fn words_from_a_list_before_say_so() {
    let mut now = day();
    now["messages"]["M1"]["source"] = json!("imported");
    let mut p = Page_::open(&now, (104, 60));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Request(8);
    p.key(KeyCode::Enter);
    p.has("In the list  “people should be able to use two coupons at once");
}

/// While it stands open here, it was answered in the app, or its asker needs it no longer.
#[test]
fn a_question_that_is_settled_elsewhere_closes() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('1'));
    let mut now = day();
    now["rev"] = json!(6);
    now["questions"]["Q1"]["answer"] = json!({"picked": 2, "at": NOW, "source": "pressed"});
    now["questions"]["Q1"]["taken_at"] = json!(NOW);
    p.come(&now);
    assert_eq!(p.page().at, Spot::Question(Key::Asked(1)));
    p.has("❯✓ Show the delivery day in the cart like this?  ");
    p.has("the assistant has read it\n   Yes, but only on phones");
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    now["rev"] = json!(7);
    now["questions"]["Q1"]["answer"]["source"] = json!("typed");
    p.come(&now);
    p.has("– Show the delivery day in the cart like this?");
    p.has("\n   answered in its session: Yes, but only on phones\n");
}

/// A number is a choice until more is typed: then it was text.
#[test]
fn typing_on_after_a_number_makes_it_text() {
    let mut p = Page_::open(&day(), (104, 52));
    p.write("2");
    assert_eq!(p.page().at, Spot::Choice(Key::Asked(1), 2));
    p.write("3");
    assert_eq!(
        p.page().at,
        Spot::Choice(Key::Asked(1), 3),
        "another choice"
    );
    p.write(" new wishes");
    assert_eq!(p.page().words.field.text, "23 new wishes");
    assert_eq!(p.page().at, Spot::Pictures(Key::Asked(1)));
    assert!(p.says().starts_with("enter to tell the assistant"));
    // Esc clears at the second press, then closes the question, and ctrl+y brings it back.
    p.has("esc twice clears");
    p.quick(KeyCode::Esc);
    p.has("esc again to clear");
    p.quick(KeyCode::Esc);
    assert!(p.page().words.field.is_empty() && p.page().open.is_some());
    p.quick(KeyCode::Esc);
    assert!(p.page().open.is_none());
    p.ctrl('y');
    assert_eq!(p.page().words.field.text, "23 new wishes");
    p.ctrl('u');
    // Only a number is never sent.
    p.write("7");
    p.key(KeyCode::Enter);
    assert!(p.says().starts_with("not sent: a number alone"));
    assert_eq!(p.page().words.field.text, "7");
}

#[test]
fn a_wish_is_there_at_once_and_becomes_what_it_is() {
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    let wish = "the receipt should show the day. is the address step out?";
    p.write(wish);
    let Action::Page(Do::Say {
        list,
        text,
        send_id,
        about,
        missing: false,
        pictures: None,
    }) = p.key(KeyCode::Enter)
    else {
        panic!("it was not sent");
    };
    assert_eq!((list.as_str(), text.as_str(), about), ("l1", wish, None));
    p.has(&format!(" sent just now: “{wish}”   on its way"));
    // It didn't arrive: back in the field, and the same again under the same id.
    p.app
        .said_sent("l1", &send_id, Err(anyhow::anyhow!("no route")), p.now);
    p.has("Not sent: the fleet server doesn't answer. Enter tries again.");
    assert_eq!(p.page().words.field.text, wish);
    let Action::Page(Do::Say { send_id: again, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent again");
    };
    assert_eq!(again, send_id);
    p.app.said_sent("l1", &send_id, Ok(6), p.now);

    let mut now = day();
    now["rev"] = json!(6);
    now["messages"]["M2"] = json!({"text": wish, "at": NOW + 1, "source": "pressed"});
    p.come(&now);
    p.has("”   being sorted");
    p.hasnt("on its way");
    // The assistant is idle: nobody sorts it now, and the page doesn't say so.
    let mut idle = fleet();
    idle.sessions[0].info.state = SessionState::Done;
    idle.sessions[0].info.status = None;
    p.app.set_snapshot(idle);
    p.has(" it becomes work");

    now["rev"] = json!(7);
    now["messages"]["M2"]["sorted_at"] = json!(NOW + 2);
    now["messages"]["M2"]["left_out"] =
        json!([{"quote": "is the address step out?", "why": "Not yet: one remark is left."}]);
    let mut r = request("Receipt shows the day", &[], "", 0);
    (r["from"], r["words"]) = (json!(2), json!("the receipt should show the day"));
    now["requests"]["R90"] = r;
    p.come(&now);
    // What is work stands there, and only what was asked is answered.
    p.hasnt("sent just now");
    p.has("queued  13");
    p.has("   you asked: “is the address step out?”");
    p.has("answered just now\n     Not yet: one remark is left.");
    // It was in view: once the page is left, it is seen.
    p.key(KeyCode::Esc);
    let left = p.app.page_left(false).unwrap();
    assert_eq!((left.at, left.seen), (NOW, vec![2]));
    assert!(p.app.page_left(true).is_none());
}

#[test]
fn a_request_opens_and_takes_words_and_is_dropped_only_after_a_question() {
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Request(8);
    p.key(KeyCode::Enter);
    p.has(" ❯▾ Coupons can be combined".trim_start());
    p.has("You asked    “people should be able to use two coupons at once, but never below zero”");
    p.has("How far      ✓ planned → ● building → ○ in review");
    p.has("Its 5 parts  ✓ two fields  ✓ the sum");
    p.has("▣ Pull request #229   in your browser");
    at_spot(&mut p, Spot::Tell(8));
    p.write("2 of them at most");
    p.has("   ❯ ✎ 2 of them at most");
    let Action::Page(Do::Say { about, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    assert_eq!(about, Some(8));
    p.has("You wrote    “2 of them at most”   on its way");
    at_spot(&mut p, Spot::Tell(8));
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Drop(8));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("Drop it? It goes off the list, with its 2 open parts");
    assert_eq!(
        p.key(KeyCode::Enter),
        Action::None,
        "keeping it is what is picked"
    );
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Char('1'));
    let want = Action::Page(Do::Drop {
        list: "l1".into(),
        request: 8,
    });
    assert_eq!(p.key(KeyCode::Enter), want);
}

/// A row that changes its stage stays while the cursor is among the requests, and what comes in above
/// the cursor doesn't move it.
#[test]
fn nothing_moves_under_the_cursor() {
    let row = |p: &mut Page_, t: &str| {
        let s = p.screen();
        let at = s.lines().position(|l| l.contains(t));
        at.unwrap_or_else(|| panic!("{t} is not in\n{s}"))
    };
    let mut p = Page_::open(&day(), (104, 30));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Request(11);
    let was = row(&mut p, " ❯ Sort by delivery time");
    let mut now = day();
    now["rev"] = json!(6);
    now["requests"]["R11"]["next"].take();
    now["requests"]["R11"]["who"] = now["requests"]["R9"]["who"].clone();
    now["questions"]["Q9"] = question("One more?", 0, &["Yes"]);
    now["requests"]["R91"] = request(
        "Asked before",
        &["planned", "building", "in review"],
        "",
        9 * DAY,
    );
    p.come(&now);
    assert_eq!(row(&mut p, " ❯ Sort by delivery time"), was);
    // It is worked on now, and stays where it was as long as the cursor is among them.
    p.has("1 worked on · 8 waiting");
    p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Asked(2));
    p.has("2 worked on · 7 waiting");
}

#[test]
fn the_chat_and_the_sessions_open_and_the_page_is_still_there() {
    let mut p = Page_::open(&day(), (104, 60));
    let opened = |a: Action| match a {
        Action::Attach(s) => s.info.session_id,
        other => panic!("{other:?}"),
    };
    p.write("half a wish");
    // Tab is the chat, whatever is open and typed.
    assert_eq!(opened(p.quick(KeyCode::Tab)), "s-assistant");
    assert_eq!(p.page().words.field.text, "half a wish");
    p.ctrl('u');
    assert_eq!(opened(p.quick(KeyCode::Right)), "s-cart");
    // What a session waits for is answered there, and the page says so.
    p.app.lists.page.as_mut().unwrap().at = Spot::Question(Key::Session("s-images".into()));
    p.key(KeyCode::Enter);
    p.has("You can say yes only in the session: pooltime on the fleet server is too old");
    assert!(p.says().starts_with("→ opens the session images"));
    assert_eq!(opened(p.quick(KeyCode::Right)), "s-images");
    let mut now = fleet();
    now.sessions
        .iter_mut()
        .find(|s| s.info.name == "Shop: images")
        .unwrap()
        .info
        .waiting_for = None;
    let s = now
        .sessions
        .iter_mut()
        .find(|s| s.info.name == "Shop: images")
        .unwrap();
    (s.info.state, s.info.status) = (SessionState::Working, Some(SessionStatus::Busy));
    p.app.set_snapshot(now);
    p.has("– images wants your permission  no longer waits for you");
}

/// A session's own question that the assistant closed: in its row while the owner is here, and else since
/// they were last here, with who closed it and why.
#[test]
fn a_question_that_the_assistant_closed_says_who_and_why() {
    let asks = |waits: bool| {
        let mut f = fleet();
        let s = f.sessions.iter_mut().find(|s| s.info.job_id == "login");
        let s = &mut s.unwrap().info;
        if waits {
            (s.state, s.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
            s.needs = Some("answer: Keep the old form?".into());
        }
        f
    };
    let closed = |sure: bool, ago: u64| {
        json!([{"session": "s-login", "name": "Shop: login", "dialog": "t1", "sure": sure,
            "asked": "Keep the old form?", "why": "the form was dropped", "at": NOW - ago}])
    };
    let by = "closed by the assistant, no longer needed: the form was dropped";
    let mut p = Page_::open(&day(), (104, 60));
    p.app.set_snapshot(asks(true));
    p.hasnt("closed by the assistant");
    p.app.set_snapshot(asks(false));
    let mut now = day();
    now["closed"] = closed(true, 0);
    p.come(&now);
    p.has(by);
    p.hasnt("no longer waits for you");
    let screen = p.screen();
    assert_eq!(
        screen.matches("closed by the assistant").count(),
        1,
        "{screen}"
    );

    // They come later.
    now["closed"] = closed(true, MINUTE);
    now["about"]["left_at"] = json!(NOW - HOUR);
    let mut p = Page_::open(&now, (104, 60));
    p.has("– Keep the old form?");
    p.has(by);
    now["closed"] = closed(false, MINUTE);
    let mut p = Page_::open(&now, (104, 60));
    p.has(
        "the assistant tried to close it as no longer needed; nobody confirmed that: the form was",
    );
    // They were here since.
    now["about"]["left_at"] = json!(NOW);
    let mut p = Page_::open(&now, (104, 60));
    p.hasnt("closed by the assistant");
}

#[test]
fn finding_looks_in_what_is_done_too() {
    let mut p = Page_::open(&day(), (104, 30));
    p.ctrl('f');
    p.write("POSTcode");
    p.has("Postcode check");
    p.hasnt("Faster search");
    p.quick(KeyCode::Down);
    p.key(KeyCode::Enter);
    p.has("❯▾ Postcode check");
    p.has("out, checked in the shop");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
}

/// `←` leads back as `esc` does, one step at a time, wherever nothing is typed.
#[test]
fn left_goes_back_to_the_sessions_a_step_at_a_time() {
    let mut p = Page_::open(&day(), (104, 60));
    assert!(p.page().open_question().is_some());
    p.quick(KeyCode::Left);
    assert!(p.app.on_page() && p.page().open_question().is_none());
    p.key(KeyCode::Left);
    assert!(!p.app.on_page());
    let own = p.app.snap.sessions[0].info.session_id.clone();
    assert_eq!(p.app.selected, Some(RowId::Session(own)));

    // Before the list was read, and when it can't be.
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    assert!(p.page().read.is_none());
    p.quick(KeyCode::Left);
    assert!(!p.app.on_page());

    // Finding.
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    p.ctrl('f');
    p.quick(KeyCode::Left);
    assert!(p.app.on_page() && p.page().find.is_none());
}

/// With text it moves the cursor there, also at its start, and leaves nothing.
#[test]
fn left_moves_the_cursor_in_what_is_typed() {
    let question = Key::Asked(1);
    for at in ["field", "own words", "find"] {
        let mut p = Page_::open(&day(), (104, 60));
        match at {
            "own words" => p.write("4"),
            _ => {
                p.quick(KeyCode::Esc);
            }
        }
        if at == "find" {
            p.ctrl('f');
        }
        p.write("ab");
        for _ in 0..3 {
            p.quick(KeyCode::Left);
        }
        p.write("x");
        let typed = p.page().typed().map(|i| i.text.as_str());
        assert_eq!(typed, Some("xab"), "{at}");
        // Once it is empty it leads back.
        p.quick(KeyCode::End);
        for _ in 0..3 {
            p.quick(KeyCode::Backspace);
        }
        assert!(p.page().typed().is_none(), "{at}");
        p.quick(KeyCode::Left);
        match at {
            "field" => assert!(!p.app.on_page()),
            "find" => assert!(p.page().find.is_none() && p.app.on_page()),
            _ => assert_eq!(p.page().at, Spot::Question(question.clone())),
        }
    }
    // By words it only ever moves.
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    for m in [KeyModifiers::ALT, KeyModifiers::CONTROL] {
        p.app.handle_key(KeyEvent::new(KeyCode::Left, m), p.now);
        assert!(p.app.on_page());
    }
}

#[test]
fn nothing_waits_and_nothing_is_left() {
    let mut l = day();
    l["questions"] = json!({});
    let mut quiet = fleet();
    quiet.sessions.retain(|s| s.info.name != "Shop: images");
    let mut p = Page_::open(&l, (104, 60));
    p.app.set_snapshot(quiet.clone());
    p.app.lists.page = None;
    p.app.open_page(&quiet.sessions[0]);
    p.screen();
    p.come(&l);
    p.has("  Nothing waits for you.");
    p.has("▸ queued  12");
    p.hasnt("to answer");
    for (_, r) in l["requests"].as_object_mut().unwrap() {
        r["closed_at"] = json!(NOW - DAY);
    }
    p.app.lists.page = None;
    p.app.open_page(&quiet.sessions[0]);
    p.screen();
    p.come(&l);
    p.has("Nothing waits for you, and nothing is on the list.");
    p.has("Type below what you want for shop, one thing or ten");
}

#[test]
fn trouble_with_the_assistant_stands_under_its_name() {
    let mut p = Page_::open(&day(), (104, 40));
    let second = |p: &mut Page_| p.screen().lines().nth(1).unwrap().to_owned();
    assert_eq!(second(&mut p), "");
    let mut away = fleet();
    away.sessions[0].offline_since = Some(NOW);
    p.app.set_snapshot(away);
    assert!(second(&mut p).starts_with("mini-1 is offline. You can answer. What you type waits."));
    p.app.connected = false;
    assert!(second(&mut p).starts_with("The fleet server doesn't answer."));
    p.app.connected = true;
    p.app.set_snapshot(fleet());
    let mut newer = day();
    newer["requests"]["R1"]["asked_at"] = json!("a new kind of time");
    p.come(&newer);
    assert!(second(&mut p).starts_with("This list was written by a newer pooltime"));
    p.has("Show the delivery day");
}

/// A double click on `Drop it…` lands on what stands there after the first one.
#[test]
fn nothing_is_dropped_by_a_second_click() {
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Request(8);
    p.key(KeyCode::Enter);
    let row = |p: &mut Page_, t: &str| {
        let s = p.screen();
        let at = s.lines().position(|l| l.contains(t));
        at.unwrap_or_else(|| panic!("{t} is not in\n{s}"))
    };
    let click = |p: &mut Page_, y: usize| {
        let area = ratatui::layout::Rect::new(0, 0, 104, 60);
        let l = layout(&p.app, area, p.now, NOW).unwrap();
        let kind = MouseEventKind::Down(MouseButton::Left);
        p.app.page_mouse(kind, l.spots[y].clone(), p.now)
    };
    let y = row(&mut p, "Drop it…");
    assert_eq!(click(&mut p, y), Action::None);
    p.has("Drop it? It goes off the list");
    for y in y..y + 6 {
        assert_eq!(click(&mut p, y), Action::None, "row {y}");
    }
}

/// Words for the assistant go, and a second `enter` answers and drops nothing that is behind them.
#[test]
fn an_enter_after_words_answers_nothing() {
    let choice = |p: &Page_| matches!(p.app.lists.page.as_ref().unwrap().at, Spot::Choice(..));
    for clears in [false, true] {
        let mut p = Page_::open(&day(), (104, 60));
        p.key(KeyCode::Down);
        while !choice(&p) {
            p.key(KeyCode::Down);
        }
        p.write("how is the cart?");
        match clears {
            true => assert_eq!(p.ctrl('c'), Action::None),
            false => assert!(matches!(
                p.key(KeyCode::Enter),
                Action::Page(Do::Say { .. })
            )),
        }
        assert!(!choice(&p));
        p.key(KeyCode::Enter);
        assert!(p.app.lists.held.is_empty(), "{}", p.screen());
    }
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Request(8);
    p.key(KeyCode::Enter);
    p.app.lists.page.as_mut().unwrap().at = Spot::Drop(8);
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    assert_eq!(p.app.lists.page.as_ref().unwrap().at, Spot::DropYes(8));
    p.app.lists.page.as_mut().unwrap().digit = None;
    p.write("wait");
    p.key(KeyCode::Enter);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
}

/// What the owner wrote outlives the page: a wish that didn't arrive, and an answer kept for later.
#[test]
fn words_are_still_there_after_the_page_was_left() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("kept for later");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    p.write("a wish");
    let Action::Page(Do::Say { send_id, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
    assert_eq!(p.app.answers_unsent().len(), 1, "it may not have arrived");
    p.app
        .said_sent("l1", &send_id, Err(anyhow::anyhow!("no route")), p.now);
    p.has("Your assistant didn't get what you wrote");
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    p.come(&day());
    assert_eq!(p.page().words.field.text, "a wish");
    p.has("Not sent: the fleet server doesn't answer.");
    p.has("4 ✎ kept for later");
    // The same words again go under the same id, whatever was sent between.
    p.quick(KeyCode::Esc);
    p.ctrl('u');
    p.write("another");
    p.key(KeyCode::Enter);
    p.write("a wish");
    let Action::Page(Do::Say { send_id: again, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    assert_eq!(again, send_id);
}

#[test]
fn own_words_go_on_in_the_field_when_their_question_is_over() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("leave it ");
    let mut now = day();
    now["rev"] = json!(6);
    now["questions"]["Q1"]["settled_at"] = json!(NOW);
    now["questions"]["Q1"]["settled"] = json!("not needed");
    p.come(&now);
    p.write("as it is");
    assert_eq!(p.page().words.field.text, "leave it as it is");
}

/// After the number of their own words, digits and a paste are those words.
#[test]
fn numbers_and_a_paste_go_into_the_own_words() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("12 days");
    p.has("4 ✎ 12 days");
    p.ctrl('u');
    p.quick(KeyCode::Esc);
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.app.page_paste("as pasted", p.now);
    p.has("4 ✎ as pasted");
    assert!(p.page().words.field.is_empty());
}

#[test]
fn enter_while_finding_never_acts_on_where_the_cursor_was() {
    let mut p = Page_::open(&day(), (104, 60));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Request(8);
    p.key(KeyCode::Enter);
    p.app.lists.page.as_mut().unwrap().at = Spot::Drop(8);
    p.ctrl('f');
    p.write("post");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert!(p.page().dropping.is_none());
    p.quick(KeyCode::Esc);
    assert_eq!(p.page().at, Spot::Drop(8), "back where it was");
}

/// A list that could not be read is asked for again; one of a newer pooltime only when it changes.
#[test]
fn a_failed_read_is_tried_again() {
    let mut p = Page_::open(&day(), (104, 40));
    let mut newer = day();
    newer["rev"] = json!(6);
    let known = |p: &mut Page_| {
        p.app
            .lists_came(Ok(heads(&json!({"lists": [newer]}))), p.now)
    };
    known(&mut p);
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::List("l1".into())));
    let lost = NotRead {
        why: "The fleet server doesn't answer.".into(),
        rev: None,
    };
    p.app.list_came("l1", Err(lost), p.now);
    assert_eq!(p.app.lists_wanted(p.now), None, "not at once");
    p.now += EVERY;
    known(&mut p);
    p.has("The fleet server doesn't answer.");
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::List("l1".into())));
    let unread = NotRead {
        why: "Update this one.".into(),
        rev: Some(6),
    };
    p.app.list_came("l1", Err(unread), p.now);
    p.now += EVERY;
    known(&mut p);
    p.has("Update this one.");
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::Heads));
    // An answer from before what is shown changes nothing.
    p.app.lists.flying = false;
    p.come(&newer);
    p.come(&day());
    assert_eq!(p.page().read.as_ref().unwrap().rev, 6);
}

/// A session alone can change how a request stands: the list keeps its `rev` then, and is read again once.
#[test]
fn a_list_whose_requests_stand_otherwise_is_read_again_once() {
    let mut p = Page_::open(&day(), (104, 52));
    let mut list = day();
    let known = |p: &mut Page_, l: &Value| {
        p.app.lists.flying = false;
        let now = p.now;
        p.app.lists_came(Ok(heads(&json!({"lists": [l]}))), now);
    };
    list["mark"] = json!("a");
    known(&mut p, &list);
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::List("l1".into())));
    // It changed once more on the way: what came is the newest all the same.
    list["mark"] = json!("b");
    p.come(&list);
    p.now += EVERY;
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::Heads));
    known(&mut p, &list);
    p.now += EVERY;
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::Heads));
}

/// While a session is open an answer that couldn't be handed over is tried again by itself; back before
/// that, it can still be changed.
#[test]
fn an_answer_that_waits_when_a_session_opens_waits_again_when_it_closes() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('1'));
    p.quick(KeyCode::Enter);
    let first = p.app.answers_due(p.now, false, false).remove(0);
    p.app
        .answer_sent(&first, Err(anyhow::anyhow!("no route")), p.now);
    let alone = p.app.answers_due(p.now, true, false).remove(0);
    assert_eq!(*alone.go.borrow(), Go::Alone);
    assert!(p.app.answers_due(p.now, false, false).is_empty());
    assert_eq!(*alone.go.borrow(), Go::Stop);
    p.has("waits for the server");
    assert!(p.app.can_change(&Key::Asked(1)));
    let alone = p.app.answers_due(p.now, true, false).remove(0);
    assert!(
        p.app.answers_due(p.now, true, true).is_empty(),
        "never twice"
    );
    assert_eq!(*alone.go.borrow(), Go::Now);
}

/// Only headings are left out at the end of the window, never what they are of.
#[test]
fn rows_that_nothing_opens_are_shown_too() {
    let mut l = day();
    for (_, r) in l["requests"].as_object_mut().unwrap() {
        if r["closed_at"].is_u64() {
            r["closed_at"] = json!(NOW - HOUR);
        }
    }
    let mut p = Page_::open(&l, (104, 24));
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().at = Spot::Fold(Fold::Finished);
    p.key(KeyCode::Enter);
    p.has("▾ finished  3");
    p.has("   Postcode check");
}

/// Kept words of a question that is over by now go on in the field, whether it was open or not.
#[test]
fn a_draft_is_not_lost_with_its_question() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("only on sundays");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
    assert!(!p.app.page_settled(), "a restart would lose it");
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    let mut now = day();
    now["questions"]["Q1"]["settled_at"] = json!(NOW);
    now["questions"]["Q1"]["settled"] = json!("not needed");
    p.come(&now);
    assert_eq!(p.page().words.field.text, "only on sundays");
    // Meant for the question: not sent as something else at once.
    p.quick(KeyCode::Esc);
    p.app.lists.page.as_mut().unwrap().moved = Some(p.now);
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    assert_eq!(p.page().words.field.text, "only on sundays");
}

/// Begun in their own words, then a choice instead: what they had begun goes nowhere by itself.
#[test]
fn a_draft_that_was_given_up_stays_out_of_the_way() {
    let given_up = || {
        let mut p = Page_::open(&day(), (104, 52));
        p.key(KeyCode::Char('4'));
        p.write("only on sun");
        p.quick(KeyCode::Up);
        p.key(KeyCode::Enter);
        assert_eq!(p.page().open_question(), Some(&Key::Asked(2)));
        p
    };
    let mut p = given_up();
    let sent = p.app.answers_due(p.now, false, false).remove(0);
    assert_eq!((sent.picked, sent.words.as_deref()), (Some(3), None));
    p.app.page_sync();
    assert!(p.page().words.field.is_empty());
    p.app.answer_sent(&sent, Ok(6), p.now);
    let mut now = day();
    now["rev"] = json!(6);
    now["questions"]["Q1"]["answer"] = json!({"picked": 3, "at": NOW, "source": "pressed"});
    now["questions"]["Q1"]["taken_at"] = json!(NOW);
    p.come(&now);
    assert!(p.page().words.field.is_empty());
    p.key(KeyCode::Char('2'));
    assert_eq!(p.page().at, Spot::Choice(Key::Asked(2), 2));
    // Changed in time, it is there again.
    let mut p = given_up();
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Up);
    p.key(KeyCode::Enter);
    p.has("4 ✎ only on sun");
}

/// A kept draft of one question never comes between the owner and another.
#[test]
fn a_draft_waits_while_another_question_is_open() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('4'));
    p.write("later");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Down);
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open_question(), Some(&Key::Asked(2)));
    let mut now = day();
    now["rev"] = json!(6);
    now["questions"]["Q1"]["settled_at"] = json!(NOW);
    now["questions"]["Q1"]["settled"] = json!("not needed");
    p.come(&now);
    assert!(p.page().words.field.is_empty());
    p.quick(KeyCode::Esc);
    p.app.page_sync();
    assert_eq!(p.page().words.field.text, "later");
}

/// It did arrive, only nobody heard: the same words later are new ones.
#[test]
fn words_that_arrived_after_all_are_not_offered_again() {
    let mut p = Page_::open(&day(), (104, 52));
    p.quick(KeyCode::Esc);
    p.write("go on");
    let Action::Page(Do::Say { send_id, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    p.app
        .said_sent("l1", &send_id, Err(anyhow::anyhow!("no route")), p.now);
    assert_eq!(p.page().words.field.text, "go on");
    let mut now = day();
    now["rev"] = json!(6);
    let key = format!("view:desk:{send_id}");
    now["messages"]["M2"] = json!({"text": "go on", "at": NOW, "source": "pressed", "key": key});
    p.come(&now);
    assert!(p.page().words.field.is_empty());
    p.hasnt("Not sent");
    p.write("go on");
    let Action::Page(Do::Say { send_id: new, .. }) = p.key(KeyCode::Enter) else {
        panic!("it was not sent");
    };
    assert_ne!(new, send_id);
    // The page has it already: it stands there once.
    p.app.said_sent("l1", &new, Ok(6), p.now);
    p.hasnt("on its way");
}

#[test]
fn finding_ends_outside_a_question_that_is_over() {
    let mut p = Page_::open(&day(), (104, 52));
    p.key(KeyCode::Char('1'));
    p.ctrl('f');
    let mut now = day();
    now["rev"] = json!(6);
    now["questions"]["Q1"]["settled_at"] = json!(NOW);
    now["questions"]["Q1"]["settled"] = json!("not needed");
    p.come(&now);
    p.quick(KeyCode::Esc);
    assert_eq!(p.page().at, Spot::Question(Key::Asked(1)));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn enter_asks_again_for_a_list_that_could_not_be_read() {
    let mut p = Page_::open(&day(), (104, 40));
    p.app.lists.page = None;
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    let unread = NotRead {
        why: "Update this one.".into(),
        rev: Some(5),
    };
    p.app.list_came("l1", Err(unread), p.now);
    p.has("Update this one. Enter tries again.");
    p.key(KeyCode::Enter);
    assert_eq!(p.app.lists_wanted(p.now), Some(Want::List("l1".into())));
}

/// Whatever the window's size and whatever is open: no panic, no row too wide, the bottom line last.
#[test]
fn it_fits_every_window() {
    // Both sides of each size from which it is drawn differently.
    let sizes = [
        (20, 10),
        (34, 6),
        (50, 16),
        (59, 19),
        (60, 20),
        (80, 24),
        (104, 29),
        (200, 30),
    ];
    for (w, h) in sizes {
        let mut p = Page_::open(&day(), (w, h));
        let mut seen = HashSet::new();
        for _ in 0..80 {
            p.quick(KeyCode::Down);
            let at = p.page().at.clone();
            if matches!(at, Spot::Request(8) | Spot::Fold(_)) && seen.insert(at.clone()) {
                p.key(KeyCode::Enter);
            }
            let s = p.screen();
            assert!(!s.lines().last().unwrap().trim().is_empty(), "{w}x{h}\n{s}");
            // The cursor is always to be seen.
            if h >= 10 && !matches!(at, Spot::Question(_) | Spot::Nowhere) {
                let rows = s.lines().take(usize::from(h) - 3);
                assert!(
                    rows.filter(|l| l.contains('❯')).count() == 1,
                    "{w}x{h} {at:?}\n{s}"
                );
            }
        }
    }
}

/// The pictures of a question open from the server's copy where it keeps one, also once the session that
/// drew them is gone.
#[test]
fn pictures_open_from_the_copy_once_their_session_is_gone() {
    let mut day = day();
    let q = &mut day["questions"]["Q1"];
    for p in q["pictures"].as_array_mut().unwrap() {
        p["session"] = json!("gone");
    }
    let open = |capabilities: &[&str]| {
        let mut p = Page_::open(&day, (104, 60));
        p.app.snap.server_capabilities = capabilities.iter().map(|c| c.to_string()).collect();
        // One that waits opens as the whole question; this one's answer is on its way.
        p.write("1");
        p.key(KeyCode::Enter);
        // Set without drawing the page, which would move the cursor off a row that shows no pictures.
        p.app.lists.page.as_mut().unwrap().at = Spot::Pictures(Key::Asked(1));
        let a = p.key(KeyCode::Enter);
        (a, p)
    };
    let (a, _) = open(&["question_pictures"]);
    let Action::Page(Do::Pictures(show)) = a else {
        panic!("{a:?}");
    };
    let copies: Vec<_> = show.pictures.iter().map(|p| p.copy.clone()).collect();
    let list = copies[0].as_ref().unwrap().0.clone();
    assert_eq!(copies, [Some((list.clone(), 1, 1)), Some((list, 1, 2))]);
    let (a, mut p) = open(&[]);
    assert_eq!(a, Action::None);
    p.has("the session that has the pictures is gone");
}
