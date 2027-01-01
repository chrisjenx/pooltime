//! The assistant's page beside its approved pictures
//! (`docs/superpowers/specs/2026-12-31-assistant-page-redesign-design.md`): the same made-up shop, drawn by
//! the real code. `DRAWN=<folder> cargo test --lib page::tests::drawn -- --ignored` writes each screen
//! as text and as HTML, under the name of its picture.

use super::levels::{at, shop};
use super::shots::{html, open};
use super::*;
use crate::fleet::list::levels::{Area, Level};
use crate::fleet::proto::{Activity, ActivityKind};

/// The sizes of the pictures.
const SIZES: [(u16, u16); 3] = [(140, 40), (120, 30), (80, 24)];

/// What is so of the request `title`, who is on it, and how long ago that did something.
struct At<'a>(&'a str, &'a str, Option<u64>, &'a str);

/// The shop of the pictures.
pub(super) fn drawn() -> (Value, Snapshot) {
    let mut l = shop(&[]);
    l["about"]["left_at"] = json!(NOW - 21 * HOUR);
    l["about"]["stages"] = json!([
        {"name": "planned", "group": "waiting"}, {"name": "building", "group": "moving"},
        {"name": "in review", "group": "moving"},
        {"name": "merged", "group": "moving", "check": "pr-merged"},
        {"name": "live", "group": "moving", "check": "live"},
        {"name": "you look", "group": "yours"}]);
    l["about"]["checks"] = json!({"live": {"does": "looks at the shop", "script": "true\n",
        "digest": "", "since": NOW - 20 * DAY, "change": 90}});
    l["about"]["moves"] = json!([
        {"area": "merge", "from": "ask", "to": "some", "at": NOW - 13 * DAY, "by": "owner"},
        {"area": "release", "from": "ask", "to": "some", "at": NOW - 20 * HOUR, "by": "yes"}]);
    l["setup"] = json!({"state": "approved", "started_at": NOW - 31 * DAY,
        "approved_at": NOW - 30 * DAY});
    super::levels::decided(&mut l);
    l["about"]["moves"] = json!([
        {"area": "merge", "from": "ask", "to": "some", "at": NOW - 13 * DAY, "by": "owner"},
        {"area": "release", "from": "ask", "to": "some", "at": NOW - 20 * HOUR, "by": "yes"}]);

    let work = SessionState::Working;
    let build = ["planned"];
    let all = [
        At(
            "Coupons can be combined",
            "coupons",
            None,
            "tests are running",
        ),
        At(
            "Vouchers that expire",
            "vouchers",
            None,
            "writes the reminder mail",
        ),
        At(
            "Refund without a call",
            "refund",
            Some(40_000),
            "the form is done, the mail is still to do",
        ),
        At(
            "Search suggests products",
            "search",
            None,
            "the index is built, the search box is still to do",
        ),
        At(
            "Login with a code by mail",
            "login",
            None,
            "its 2 subagents run the tests",
        ),
        At(
            "Export of the order history",
            "export",
            None,
            "started 50 minutes ago",
        ),
        At(
            "Sort by delivery time",
            "sorting",
            Some(MINUTE),
            "started 25 minutes ago",
        ),
        At(
            "Faster checkout on phones",
            "checkout",
            None,
            "answers the review of #244",
        ),
        At(
            "Address step",
            "address",
            None,
            "second review of #240, one remark left",
        ),
        At("Delivery day in the cart", "cart", Some(3 * HOUR), ""),
        At("Old test orders", "clean orders", Some(HOUR), ""),
        At("Slow product images", "images", None, ""),
        At("Sizes in a table", "sizes", Some(3 * HOUR), ""),
    ];
    let mut f = fleet();
    f.sessions.truncate(1);
    let mut requests = Vec::new();
    for (i, At(title, who, active, says)) in all.iter().enumerate() {
        let ago = (i as u64 + 2) * HOUR;
        requests.push(on(request(title, &build, says, ago), who));
        let mut s = session(who, work, says);
        let kind = match (*who, active) {
            ("sizes" | "cart" | "clean orders", _) => ActivityKind::Idle,
            (_, Some(_)) => ActivityKind::Background,
            (_, None) => ActivityKind::Active,
        };
        s.info.activity = Some(Activity {
            kind,
            since: active.map(|a| NOW - a),
            ..Activity::default()
        });
        if *who == "images" {
            s.info.state = SessionState::Blocked;
            s.info.status = Some(SessionStatus::Waiting);
            s.info.waiting_for = Some("permission prompt".into());
            s.info.started_at = Some(NOW - 40 * MINUTE);
        }
        f.sessions.push(s);
    }
    let question = |q: &str, n: u64| {
        let mut q = day()["questions"][q].clone();
        q["request"] = json!(n);
        q
    };
    l["questions"] = json!({"Q1": question("Q1", 10), "Q2": question("Q4", 11),
        "Q3": question("Q6", 0)});
    l["questions"]["Q3"]["request"].take();
    let one = |(i, r): (usize, Value)| (format!("R{}", i + 1), r);
    l["requests"] = Value::Object(requests.into_iter().enumerate().map(one).collect());
    (l, f)
}

/// The page of `l`, as a server has it that says which sessions are the assistant's.
fn shown(l: &Value, f: Snapshot, size: (u16, u16)) -> Page_ {
    let mut p = open(l, f, size);
    let ids: Vec<String> = (p.app.snap.sessions.iter().skip(1))
        .map(|s| s.info.session_id.clone())
        .collect();
    let mut head = l.clone();
    head["sessions"] = json!(ids);
    let now = p.now;
    p.app.lists_came(Ok(heads(&json!({"lists": [head]}))), now);
    p.screen();
    p
}

/// The assistant's own page, opened with ctrl+x.
fn itself(size: (u16, u16)) -> Page_ {
    let (l, f) = drawn();
    let mut p = shown(&l, f, size);
    p.ctrl('x');
    p
}

/// What the server says of each request of [`drawn`], and the rest of what the pictures of the list have.
pub(super) fn listed() -> (Value, Snapshot) {
    let (mut l, mut f) = drawn();
    for s in &mut f.sessions {
        if s.info.session_id == "s-sizes" {
            s.info.activity.as_mut().unwrap().since = Some(NOW - 3 * HOUR);
        }
    }
    let mut all = Vec::new();
    let parts = [("R1", 3, 5), ("R2", 2, 4)];
    let done = [
        "the form is done, the mail is still to do",
        "the index is built, the search box is still to do",
    ];
    for n in 1..=13u64 {
        let key = format!("R{n}");
        let r = &mut l["requests"][&key];
        let who = r["who"][0].clone();
        let (id, name) = (who["id"].clone(), who["name"].clone());
        let by = json!({"id": id, "name": name, "says": r["line"]});
        let mut stands = match n {
            10 => json!({"state": "answer", "asks": ["Q1"]}),
            11 => json!({"state": "answer", "asks": ["Q2"]}),
            12 => json!({"state": "answer", "asks": ["session:s-images"]}),
            13 => json!({"state": "stuck", "who": by, "stuck":
                {"why": "idle", "at": NOW - 3 * HOUR, "told_at": NOW - 2 * HOUR}}),
            _ => json!({"state": "working", "who": by}),
        };
        if let Some((_, done, of)) = parts.iter().find(|(k, ..)| *k == key) {
            stands["parts"] = json!({"done": done, "of": of});
        }
        if done.iter().any(|d| r["line"] == *d) {
            r["line_at"] = json!(NOW - 40_000);
        }
        r["stands"] = stands;
        r["asked_at"] = json!(NOW - 40 * DAY + n * HOUR);
    }
    let passed = ["planned", "building", "in review", "merged", "live"];
    let yesterday = NOW - 17 * HOUR;
    for (title, at) in [
        ("Postcode check", yesterday),
        ("Faster search", yesterday),
        ("Wish list", NOW - 4 * DAY),
    ] {
        let mut r = request(title, &passed, "", 9 * DAY);
        let proof = if at == yesterday {
            "release 2.4"
        } else {
            "release 2.3"
        };
        r["stands"] = json!({"state": "close", "live": {"since": at, "proof": proof},
            "press": {"title": title, "closes": true}});
        all.push(r);
    }
    let mut r = request("Search by colour", &["planned"], "", 9 * DAY);
    r["stands"] = json!({"state": "stuck", "stuck":
        {"why": "ended", "at": NOW - 6 * HOUR, "told_at": NOW - 40 * MINUTE}});
    all.push(r);
    let morning = NOW + 20 * HOUR;
    for (title, what, look) in [
        (
            "Cart remembers you",
            "the checks of #241",
            NOW + 50 * MINUTE,
        ),
        (
            "Fewer steps to pay",
            "the checks of #238",
            NOW + 51 * MINUTE,
        ),
        ("Dark footer", "a review of #246", NOW + 2 * HOUR),
        (
            "Order mails go out twice",
            "the next release: #236 is merged",
            morning,
        ),
        (
            "Footer links to the returns page",
            "the next release: #243 is merged",
            morning,
        ),
        (
            "Receipt as a PDF",
            "the next release: #239 is merged",
            morning,
        ),
        (
            "Phone number is asked for again",
            "the delivery service's answer",
            morning + HOUR,
        ),
    ] {
        let mut r = next(
            request(title, &["planned"], "", 9 * DAY),
            "then it goes on",
            look,
        );
        r["stands"] = json!({"state": "waiting", "for": what, "look": look});
        all.push(r);
    }
    let queued = ["Gift cards", "Shop in French"].map(str::to_owned);
    let more = (3..=18).map(|n| format!("An idea, number {n}"));
    for (i, title) in queued.into_iter().chain(more).enumerate() {
        let mut r = request(&title, &[], "", (30 - i as u64) * DAY);
        r["stands"] = json!({"state": "queued"});
        all.push(r);
    }
    let its = l["requests"].as_object_mut().unwrap();
    for (i, r) in all.into_iter().enumerate() {
        its.insert(format!("R{}", i + 20), r);
    }
    // The parts of the one that is opened.
    for (i, (title, state)) in [
        ("two fields", "closed"),
        ("the sum", "closed"),
        ("never below zero", "closed"),
        ("mail", "working"),
        ("refund", "queued"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = request(title, &[], "", 2 * DAY);
        r["parent"] = json!(1);
        r["stands"] = json!({"state": state, "part": true});
        if state == "closed" {
            r["closed_at"] = json!(NOW - DAY);
        }
        its.insert(format!("R{}", i + 90), r);
    }
    let first = &mut its["R1"];
    first["words"] =
        json!("people should be able to use two coupons at once, but never below zero");
    first["asked_at"] = json!(NOW - 20 * HOUR - 50 * DAY);
    first["links"] = json!(["https://github.com/example/shop/pull/229"]);
    l["questions"]["Q3"]["at"] = json!(NOW - 20 * MINUTE);
    let mut c = super::levels::rule_change();
    c["at"] = json!(NOW - 5 * MINUTE);
    l["changes"] = json!({"C1": c});
    l["about"]["left_at"] = json!(NOW - 24 * HOUR);
    l["messages"] = json!({
        "M1": {"text": "all of it", "at": NOW - 50 * DAY, "source": "imported",
            "sorted_at": NOW - 49 * DAY},
        "M2": {"text": "can people pick a saturday?", "at": NOW - 5 * HOUR, "source": "pressed",
            "sorted_at": NOW - 4 * HOUR, "left_out": [{"quote": "can people pick a saturday?",
                "why": "Not today: the delivery service has it for 2 € more per parcel, but it is \
                    off in your contract."}]},
        "M3": {"text": "is the mail part in this release?", "at": NOW - 5 * MINUTE,
            "source": "pressed", "about": 1},
    });
    (l, f)
}

/// The page with the list of the pictures.
fn list(size: (u16, u16)) -> Page_ {
    let (l, f) = listed();
    let mut p = shown(&l, f, size);
    p.app.page_begin(p.now);
    p.screen();
    p
}

/// Each picture with its name.
fn all() -> Vec<(String, Page_)> {
    let mut out = Vec::new();
    for size in SIZES {
        let mut take = |name: &str, p: Page_| out.push((format!("{}_{name}", size.0), p));
        take("main", list(size));
        let mut p = list(size);
        p.key(KeyCode::Esc);
        at(&mut p, Spot::Request(1));
        p.key(KeyCode::Enter);
        take("request", p);
        let mut p = list(size);
        p.key(KeyCode::Esc);
        at(&mut p, Spot::Assistant);
        take("lower", p);
        take("itself", itself(size));
        let release = || {
            let mut p = itself(size);
            at(&mut p, Spot::Area(Area::Release));
            p.key(KeyCode::Enter);
            p
        };
        take("level", release());
        let mut p = release();
        p.key(KeyCode::Char('3'));
        take("level_3", p);
        let mut p = release();
        p.key(KeyCode::Esc);
        take("level_esc", p);
        let mut p = release();
        p.key(KeyCode::Char('3'));
        p.key(KeyCode::Enter);
        let (mut l, _) = drawn();
        let moves = l["about"]["moves"].as_array_mut().unwrap();
        moves.push(
            json!({"area": "release", "from": "some", "to": "all", "at": NOW, "by": "owner"}),
        );
        l["rev"] = json!(6);
        p.come(&l);
        take("level_set", p);
        let mut p = itself(size);
        at(&mut p, Spot::Fold(Fold::Sessions));
        p.key(KeyCode::Enter);
        assert_eq!(p.page().at, Spot::Session("s-coupons".into()));
        at(&mut p, Spot::Session("s-login".into()));
        take("sessions", p);
    }
    out
}

#[test]
#[ignore = "writes the screens: see above"]
fn write_them() {
    let Ok(folder) = std::env::var("DRAWN") else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    for (name, mut p) in all() {
        let file = std::path::Path::new(&folder).join(name);
        std::fs::write(file.with_extension("txt"), p.screen()).unwrap();
        std::fs::write(file.with_extension("html"), html(&mut p)).unwrap();
    }
}

#[test]
fn the_level_that_is_set_says_what_it_means() {
    let mut p = itself((140, 40));
    at(&mut p, Spot::Area(Area::Release));
    p.key(KeyCode::Enter);
    p.has("↑↓ or 1–3 move · enter sets the one at ❯");
    p.has("esc changes nothing: Releases stays at “ask about some”");
    p.key(KeyCode::Char('3'));
    assert_eq!(p.page().at, Spot::Level(Area::Release, Level::All));
    p.has("enter sets it: from now on it makes every release without asking you");
    p.key(KeyCode::Enter);
    p.hasnt("Set: ");
    let (mut l, _) = drawn();
    let moves = l["about"]["moves"].as_array_mut().unwrap();
    moves.push(json!({"area": "release", "from": "some", "to": "all", "at": NOW, "by": "owner"}));
    l["rev"] = json!(6);
    p.come(&l);
    p.has("Set: from now on it makes every release without asking you.");
    p.has("you set it just now");
}

/// Nothing of the work stands on the own page, and nothing of the settings on the list.
#[test]
fn settings_and_sessions_are_behind_ctrl_x_and_not_on_the_list() {
    let (l, f) = drawn();
    let mut p = shown(&l, f, (140, 90));
    for own in [
        "What it may decide",
        "How work gets done here",
        "Its sessions",
    ] {
        p.hasnt(own);
    }
    p.has("The assistant");
    at(&mut p, Spot::Assistant);
    p.key(KeyCode::Enter);
    for own in [
        "What it may decide",
        "How work gets done here",
        "Its sessions",
    ] {
        p.has(own);
    }
    p.hasnt("Coupons can be combined");
    // Back to where they were.
    p.key(KeyCode::Esc);
    assert_eq!(p.page().at, Spot::Assistant);
    p.has("Coupons can be combined");
    // Once more on the own page: the box that pauses it.
    p.ctrl('x');
    p.has("What it may decide");
    p.ctrl('x');
    p.has("Turn off");
}

#[test]
fn sessions_of_the_project_that_are_not_its_own_stand_apart() {
    let (l, f) = drawn();
    let mut p = shown(&l, f, (140, 90));
    // One that works on nothing of the list, and that the assistant didn't start.
    let mut f = p.app.snap.clone();
    f.sessions
        .push(session("by-hand", SessionState::Working, "theirs"));
    p.app.set_snapshot(f);
    p.ctrl('x');
    p.has("13   ");
    p.has("Others");
    p.hasnt("by-hand");
    at(&mut p, Spot::Fold(Fold::Beside));
    p.key(KeyCode::Enter);
    p.has("by-hand");
    // A server that doesn't say whose they are: all stand together.
    let mut head = l.clone();
    head["sessions"].take();
    let now = p.now;
    p.app.lists_came(Ok(heads(&json!({"lists": [head]}))), now);
    p.hasnt("Others");
}

#[test]
fn a_paused_one_says_so_on_its_page() {
    let (mut l, f) = drawn();
    l["about"]["running"] = json!("paused");
    let mut p = shown(&l, f, (140, 60));
    p.ctrl('x');
    p.has("It is paused");
    p.has("Let it go on or turn it off");
    p.hasnt("It is on");
}

/// One whose list was made without a set-up, by a server from before there were levels.
#[test]
fn without_levels_and_set_up_the_own_page_says_what_there_is() {
    let (mut l, f) = drawn();
    for gone in ["setup", "areas"] {
        l.as_object_mut().unwrap().remove(gone);
    }
    for gone in ["levels", "moves", "decisions"] {
        l["about"].as_object_mut().unwrap().remove(gone);
    }
    l["about"]["stages"] = json!([]);
    let mut p = shown(&l, f, (140, 60));
    p.ctrl('x');
    p.has("It was not set up here");
    p.has("Nothing yet: it asks you.");
    p.has("nothing agreed yet");
}

/// In any window, each place of the own page comes into view with the cursor.
#[test]
fn all_of_the_own_page_can_be_reached_in_a_small_window() {
    for size in [(140, 40), (80, 24), (60, 16), (40, 12), (24, 8)] {
        let mut p = itself(size);
        at(&mut p, Spot::Area(Area::Release));
        p.key(KeyCode::Enter);
        let mut seen = 0;
        for _ in 0..80 {
            let was = p.page().at.clone();
            p.key(KeyCode::Down);
            let screen = p.screen();
            assert!(
                size.1 < 10 || screen.contains('❯'),
                "{size:?} {:?}\n{screen}",
                p.page().at
            );
            seen += usize::from(p.page().at != was);
        }
        assert!(seen > 10, "{size:?}: {seen}");
        assert!(matches!(p.page().at, Spot::Fold(_)), "{:?}", p.page().at);
    }
}
