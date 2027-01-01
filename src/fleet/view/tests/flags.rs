//! The flags sessions raise for their owner, in the list and the peek.

use super::*;
use crate::fleet::proto::{Activity, ActivityKind, Automated, FlagSource, Moving, NeedsYou};
use crate::fleet::view::app::Action;
use crate::fleet::view::client::{tests::at, Client};
use crate::fleet::view::model::{
    counts, entries, needs_input, needs_owner, section_key, still_working, Entry, Filter, Group,
    GroupKey, ViewMode,
};
use crate::fleet::view::ui::{AMBER, GREY, RED};
use crate::fleet::view::{send_dismissal, Msg};

const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;
const PHONE: &str = "Plug in your iPhone";
const LONG: &str = "Unlock the iPhone, tap Trust on the dialog and keep it plugged in until the \
                    device tests have run on both devices";

pub(super) fn flag(what: &str, ago: u64) -> NeedsYou {
    NeedsYou {
        what: what.into(),
        since: NOW - ago,
        ..Default::default()
    }
}

/// The same read from a shell that waits, which is all its session does.
pub(super) fn shell_flag(what: &str, ago: u64) -> NeedsYou {
    NeedsYou {
        blocked: true,
        source: FlagSource::Shell,
        shell_id: Some("b1".into()),
        ..flag(what, ago)
    }
}

fn background(s: &mut FleetSession, label: &str) {
    s.info.activity = Some(Activity {
        kind: ActivityKind::Background,
        label: label.into(),
        ..Default::default()
    });
}

/// 25 sessions: three flagged, one of them also at a question, and one only at a question.
pub(super) fn flagged_fleet() -> Snapshot {
    let mut out: Vec<FleetSession> = Vec::new();
    let mut add = |machine: &str, name: &str, state, mins: u64, pr: u64, text: &str| {
        let mut s = sess(machine, name, state, mins * 60, text);
        // As listed here, from the top.
        s.info.order = Some(1_000 - out.len() as u64);
        if matches!(state, SessionState::Done | SessionState::Stopped) {
            s.info.finished_at = Some(NOW - mins * MIN);
        }
        if pr > 0 {
            s.info.prs = vec![PrInfo {
                number: pr,
                title: format!("Work of {name}"),
                state: "open".into(),
                checks_passed: 3,
                ..Default::default()
            }];
        }
        out.push(s);
        out.len() - 1
    };
    use SessionState::{Blocked, Done, Working};
    let day = 24 * 60;
    let pinned = add(
        "laptop",
        "release notes",
        Working,
        day,
        0,
        "Drafting the 2.4 changelog",
    );
    let which = "Which line should the empty cart show? Keep the short one, or the friendly one \
                 with the picture?";
    add("mini-1", "checkout-copy", Blocked, 180, 88, which);
    let tests = "Running the unit tests on the simulator";
    let phone = add("mini-1", "device tests", Working, 2 * day, 412, tests);
    let mock = add("laptop", "mock review", Done, 3 * day, 0, "");
    let bundle = "Which bundle id should the test build use?";
    let push = add("mini-2", "push setup", Blocked, 2 * day, 415, bundle);
    add(
        "mini-1",
        "coupon stacking",
        Working,
        25,
        91,
        "Running the checkout tests",
    );
    let index = add(
        "mini-2",
        "search index",
        Working,
        60,
        0,
        "Rebuilding the index",
    );
    add(
        "mini-2",
        "flaky login test",
        Working,
        180,
        0,
        "Bisecting the login failure",
    );
    add(
        "mini-1",
        "photo upload",
        Working,
        50,
        402,
        "Writing the resize worker",
    );
    let price = add(
        "laptop",
        "price rounding",
        Working,
        120,
        0,
        "Checking every currency",
    );
    add(
        "mini-2",
        "map tiles",
        Working,
        12,
        0,
        "Reading the tile cache",
    );
    add(
        "mini-1",
        "invoice export",
        Working,
        240,
        398,
        "Running the export against last month",
    );
    add(
        "laptop",
        "dark mode",
        Working,
        35,
        407,
        "Fixing the contrast of the price tags",
    );
    add(
        "mini-2",
        "onboarding copy",
        Working,
        18,
        0,
        "Rewriting the second screen",
    );
    add(
        "mini-1",
        "rate limiter",
        Working,
        60,
        0,
        "Load test at 200 requests a second",
    );
    let cache = add("mini-2", "cache warmup", Working, 6, 0, "");
    add(
        "laptop",
        "tidy README",
        Done,
        120,
        395,
        "Shortened the install section to five steps",
    );
    add(
        "mini-1",
        "trip dates fix",
        Done,
        day,
        390,
        "Fixed the off-by-one in the return date",
    );
    add(
        "mini-2",
        "seo titles",
        Done,
        3 * day,
        377,
        "Every product page has its own title",
    );
    add("laptop", "old invoices", Done, 6 * day, 0, "");
    let idle = add("laptop", "analytics spike", Working, 300, 0, "");
    let nightly = add(
        "mini-2",
        "nightly run",
        Working,
        180,
        0,
        "Waiting for the test iPad",
    );
    let auto = add("mini-2", "nightly links", Working, 180, 0, "Checking links");
    add(
        "mini-2",
        "nightly deps",
        Working,
        180,
        0,
        "Updating packages",
    );
    add("mini-1", "nightly backup", Working, 180, 0, "Copying");
    out[pinned].info.pinned = true;
    out[phone].info.needs_you = Some(flag(PHONE, 7 * HOUR));
    background(&mut out[phone], "waiting on 1 background shell");
    out[mock].info.needs_you = Some(shell_flag("Send feedback on the cart mock", 40 * MIN));
    background(&mut out[mock], "waiting on 1 background shell");
    out[push].info.needs_you = Some(flag("Add the APNs key to Bitwarden", 2 * HOUR));
    background(&mut out[index], "waiting on 2 subagents");
    background(&mut out[price], "waiting on 1 background shell");
    background(&mut out[cache], "waiting on 3 subagents");
    out[idle].info.activity = Some(Activity {
        kind: ActivityKind::Idle,
        label: "idle".into(),
        ..Default::default()
    });
    out[nightly].info.needs_you = Some(flag("Plug in the test iPad", 3 * HOUR));
    for s in &mut out[nightly..auto + 3] {
        s.info.automated = Some(Automated::default());
    }
    Snapshot {
        machines: ["laptop", "mini-1", "mini-2"]
            .map(|m| MachineInfo {
                repos: vec![],
                ..machine(m, &format!("{m}.local"), true)
            })
            .into(),
        sessions: out,
        ..Default::default()
    }
}

fn flagged_app() -> App {
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.local_cc = Some("2.1.333 (Claude Code)".into());
    a.set_snapshot(flagged_fleet());
    on(&mut a, "device tests");
    a
}

pub(super) fn sid(a: &App, name: &str) -> String {
    let all = &a.snap.sessions;
    let s = all.iter().find(|s| s.info.name == name).expect(name);
    s.info.session_id.clone()
}

fn on(a: &mut App, name: &str) {
    let id = sid(a, name);
    a.select(&RowId::session(&id));
    assert_eq!(a.selected, Some(RowId::session(&id)), "{name} is listed");
}

/// The fleet's snapshot with session `name` changed.
fn with(a: &mut App, name: &str, f: impl FnOnce(&mut SessionInfo)) {
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut().find(|s| s.info.name == name);
    f(&mut s.expect(name).info);
    a.set_snapshot(snap);
}

fn opt_d(a: &mut App, now: Instant) -> Action {
    a.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT), now)
}

fn press(a: &mut App, code: KeyCode) -> Action {
    a.handle_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

fn row(a: &App, name: &str, w: u16) -> String {
    let text = screen(a, w, 60);
    let row = text.lines().find(|l| {
        let l = l.trim_start_matches('❯').trim_start();
        l.chars().skip(2).collect::<String>().starts_with(name)
    });
    row.unwrap_or_else(|| panic!("no row {name}: {text}"))
        .to_owned()
}

/// The title of the group session `name` is listed under.
fn group(a: &App, name: &str) -> String {
    let id = sid(a, name);
    let mut title = String::new();
    for e in entries(
        &a.snap,
        &a.filter(),
        a.mode,
        &Default::default(),
        &Default::default(),
        |_| false,
    ) {
        match e {
            Entry::Header(h) => title = h.title,
            Entry::Session(i) if a.snap.sessions[i].info.session_id == id => return title,
            Entry::Session(_) | Entry::SetUp => {}
        }
    }
    panic!("{name} is not listed");
}

/// The colour of the text of `name`'s row, and of its glyph.
fn colours(a: &App, name: &str, text: &str) -> (Color, Color) {
    let buf = rendered(a, 120, 60);
    let (_, y) = find(&buf, &format!(" {name} "));
    let line: String = (0..120).map(|x| buf[(x, y)].symbol()).collect();
    let at = line
        .find(text)
        .unwrap_or_else(|| panic!("{text:?} in {line}"));
    let x = line[..at].chars().count() as u16;
    (buf[(x, y)].fg, buf[(2, y)].fg)
}

fn packing() -> Moving {
    Moving {
        move_id: "m0123456789abcdef".into(),
        to: "mini-2".into(),
        from: "mini-1".into(),
        step: crate::fleet::proto::MoveStep::Packing,
        detail: None,
        error: None,
        started_at: "2026-01-01T00:00:00Z".into(),
    }
}

fn dismissed_ids(sent: &[FleetSession]) -> Vec<String> {
    sent.iter().map(|s| s.info.session_id.clone()).collect()
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn the_list_with_three_flags_and_a_question() {
    let mut a = flagged_app();
    let want = r#"
 ▐▛███▛█   Claude Code fleet · pooltime vVERSION · Claude Code v2.1.333
▝▜██████▀  New sessions: any machine
 ▝▝   ▝▝   4 awaiting input · 12 working · 1 idle · 4 completed · 4 automated

  Pinned
  ✻ release notes     Drafting the 2.4 changelog                                                       laptop         1d

  Needs input
  ✻ checkout-copy     Which line should the empty cart show? Keep the short one, or the friendly one…  mini-1   #88   3h
❯ ✻ device tests      Plug in your iPhone · still working                                              mini-1  #412   7h
  ✻ mock review       Send feedback on the cart mock                                                   laptop        40m
  ✻ push setup        Add the APNs key to Bitwarden · Which bundle id should the test build use?       mini-2  #415   2h

  Working
  ✻ coupon stacking   Running the checkout tests                                                       mini-1   #91  25m
  ✻ search index      waiting on 2 subagents · Rebuilding the index                                    mini-2         1h
  ✻ flaky login test  Bisecting the login failure                                                      mini-2         3h
  ✻ photo upload      Writing the resize worker                                                        mini-1  #402  50m
  ✻ price rounding    waiting on 1 background shell · Checking every currency                          laptop         2h
  ✻ map tiles         Reading the tile cache                                                           mini-2        12m
  ✻ invoice export    Running the export against last month                                            mini-1  #398   4h
  ✻ dark mode         Fixing the contrast of the price tags                                            laptop  #407  35m
  ✻ onboarding copy   Rewriting the second screen                                                      mini-2        18m
  ✻ rate limiter      Load test at 200 requests a second                                               mini-1         1h
  ✻ cache warmup      waiting on 3 subagents                                                           mini-2         6m

  Completed
  ∙ tidy README       Shortened the install section to five steps                                      laptop  #395   2h
  ∙ trip dates fix    Fixed the off-by-one in the return date                                          mini-1  #390   1d
  ∙ seo titles        Every product page has its own title                                             mini-2  #377   3d
  ∙ old invoices                                                                                       laptop         6d

  Idle
  ◦ analytics spike                                                                                    laptop         5h

  Automated 4 · 1 waiting · 3 working

────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯ describe a task for a new session
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  enter to open · space to reply · opt+d to dismiss · ctrl+x to remove · ? for shortcuts       on any machine · ctrl+o"#
        .replace("VERSION", env!("CARGO_PKG_VERSION"));
    assert_eq!(screen(&a, 120, 42), want);
    a.width = 80;
    let want = r#"
 ▐▛███▛█   Claude Code fleet · pooltime vVERSION · Claude Code v2.1.333
▝▜██████▀  New sessions: any machine
 ▝▝   ▝▝   4 awaiting input · 12 working · 1 idle · 4 completed · 4 automated

  Pinned
  ✻ release notes     Drafting the 2.4 changelog               laptop         1d

  Needs input
  ✻ checkout-copy     Which line should the empty cart show?…  mini-1   #88   3h
❯ ✻ device tests      Plug in your iPhone · still working      mini-1  #412   7h
  ✻ mock review       Send feedback on the cart mock           laptop        40m
  ✻ push setup        Add the APNs key to Bitwarden · Which …  mini-2  #415   2h

  Working
  ✻ coupon stacking   Running the checkout tests               mini-1   #91  25m
  ✻ search index      waiting on 2 subagents · Rebuilding th…  mini-2         1h
  ✻ flaky login test  Bisecting the login failure              mini-2         3h
  ✻ photo upload      Writing the resize worker                mini-1  #402  50m
  ✻ price rounding    waiting on 1 background shell · Checki…  laptop         2h
  ✻ map tiles         Reading the tile cache                   mini-2        12m
  ✻ invoice export    Running the export against last month    mini-1  #398   4h
  ✻ dark mode         Fixing the contrast of the price tags    laptop  #407  35m
  ✻ onboarding copy   Rewriting the second screen              mini-2        18m
  ✻ rate limiter      Load test at 200 requests a second       mini-1         1h
  ✻ cache warmup      waiting on 3 subagents                   mini-2         6m"#
        .replace("VERSION", env!("CARGO_PKG_VERSION"));
    let got = screen(&a, 80, 50);
    assert!(got.starts_with(&want), "{got}");
    assert!(
        got.ends_with("\n  enter to open · space to reply · opt+d to dismiss · ? for shortcuts")
    );
}

#[test]
fn a_flagged_working_session_lists_under_needs_input() {
    let mut a = flagged_app();
    with(&mut a, "device tests", |i| i.needs_you = None);
    let before = counts(&a.snap);
    assert_eq!(group(&a, "device tests"), "Working");
    with(&mut a, "device tests", |i| {
        i.needs_you = Some(flag(PHONE, HOUR));
    });
    assert_eq!(group(&a, "device tests"), "Needs input");
    let after = counts(&a.snap);
    assert_eq!(
        (after.blocked, after.working),
        (before.blocked + 1, before.working - 1)
    );
    // A reply to it is a message still: it answers no dialog.
    let s = &a.snap.sessions[2].info;
    assert!(needs_owner(s) && !needs_input(s));
}

#[test]
fn its_row_says_what_and_for_how_long() {
    let mut a = flagged_app();
    let tests = row(&a, "device tests", 120);
    assert!(
        tests.contains(" Plug in your iPhone · still working  "),
        "{tests}"
    );
    assert!(tests.ends_with("  7h"), "since it was raised: {tests}");
    assert!(!tests.contains("needs you"), "{tests}");
    assert!(!tests.contains("simulator"), "{tests}");
    assert_eq!(colours(&a, "device tests", PHONE), (GREY, AMBER));
    // Nothing else to do: stopped, like the rest of the group.
    let mock = row(&a, "mock review", 120);
    assert!(
        mock.contains(" Send feedback on the cart mock   "),
        "{mock}"
    );
    let push = row(&a, "push setup", 120);
    let both = "Add the APNs key to Bitwarden · Which bundle id should the test build use?";
    assert!(push.contains(both), "{push}");
    assert_eq!(colours(&a, "push setup", "Add the"), (GREY, AMBER));
    // It moves only while the session works.
    for (name, moves) in [
        ("device tests", true),
        ("mock review", false),
        ("push setup", false),
    ] {
        a.tick = 0;
        let still = row(&a, name, 120);
        a.tick = 1;
        assert_eq!(row(&a, name, 120) != still, moves, "{name}");
    }
    assert!(!screen(&a, 120, 60).contains("stuck"));
}

#[test]
fn still_working_is_the_servers_rule() {
    let mut s = sess("m", "s", SessionState::Working, 60, "x");
    assert!(!still_working(&s.info), "no flag");
    s.info.needs_you = Some(flag(PHONE, HOUR));
    assert!(still_working(&s.info));
    let mut blocked = s.clone();
    blocked.info.needs_you.as_mut().unwrap().blocked = true;
    assert!(!still_working(&blocked.info), "it says so");
    let mut asks = s.clone();
    asks.info.status = Some(SessionStatus::Waiting);
    assert!(!still_working(&asks.info), "it is at a question");
    s.info.state = SessionState::Done;
    assert!(!still_working(&s.info), "it came to rest");
    background(&mut s, "waiting on 1 subagent");
    assert!(still_working(&s.info));
}

#[test]
fn a_long_what_keeps_still_working_until_too_little_is_left_of_it() {
    let mut a = flagged_app();
    with(&mut a, "device tests", |i| {
        i.needs_you = Some(flag(LONG, 7 * HOUR));
    });
    for (w, want) in [
        (
            80,
            "❯ ✻ device tests      Unlock the iPhone, tap… · still working  mini-1  #412   7h",
        ),
        (
            120,
            "❯ ✻ device tests      Unlock the iPhone, tap Trust on the dialog and keep it plugged… · still working  mini-1  #412   7h",
        ),
        (
            200,
            "❯ ✻ device tests      Unlock the iPhone, tap Trust on the dialog and keep it plugged in until the device tests have run on both devices · still working                                mini-1  #412   7h",
        ),
    ] {
        assert_eq!(row(&a, "device tests", w), want);
    }
    // 35 for the text: 19 beside the tail are too few.
    let narrow = row(&a, "device tests", 76);
    assert!(
        narrow.contains("Unlock the iPhone, tap Trust on th…  mini-1"),
        "{narrow}"
    );
    let least = row(&a, "device tests", 77);
    assert!(
        least.contains("Unlock the iPhone, … · still working  mini-1"),
        "{least}"
    );
}

#[test]
fn outside_needs_input_a_flag_says_needs_you_in_amber() {
    let mut a = flagged_app();
    with(&mut a, "release notes", |i| {
        i.needs_you = Some(flag("Sign the release build", 20 * MIN));
    });
    assert_eq!(group(&a, "release notes"), "Pinned");
    assert_eq!(counts(&a.snap).blocked, 5, "it waits all the same");
    let r = row(&a, "release notes", 120);
    assert!(
        r.contains(" needs you: Sign the release build · still working  "),
        "{r}"
    );
    assert!(r.ends_with(" 20m"), "{r}");
    assert_eq!(colours(&a, "release notes", "needs you:"), (AMBER, AMBER));
    // By folder no header says it.
    a.mode = ViewMode::Folder;
    let r = row(&a, "device tests", 120);
    assert!(
        r.contains(" needs you: Plug in your iPhone · still working  "),
        "{r}"
    );
    assert_eq!(colours(&a, "device tests", "needs you:"), (AMBER, AMBER));
    assert!(row(&a, "checkout-copy", 120).contains("Needs input · Which line"));
}

#[test]
fn a_flagged_automated_session_stays_in_its_group() {
    let mut a = flagged_app();
    assert_eq!(group(&a, "nightly run"), "Automated");
    assert_eq!((counts(&a.snap).blocked, counts(&a.snap).automated), (4, 4));
    let text = screen(&a, 120, 60);
    assert!(
        text.contains("  Automated 4 · 1 waiting · 3 working"),
        "{text}"
    );
    a.collapsed.clear();
    let r = row(&a, "nightly run", 120);
    assert!(
        r.contains(" needs you: Plug in the test iPad · still working  "),
        "{r}"
    );
    assert_eq!(colours(&a, "nightly run", "needs you:"), (AMBER, AMBER));
}

#[test]
fn a_row_that_is_offline_moving_or_armed_says_what_it_did() {
    let text = |f: &dyn Fn(&mut FleetSession), flagged: bool| {
        let mut a = flagged_app();
        let mut snap = a.snap.clone();
        if !flagged {
            snap.sessions[2].info.needs_you = None;
        }
        f(&mut snap.sessions[2]);
        a.set_snapshot(snap);
        let r = row(&a, "device tests", 120);
        r.chars().skip(22).take(79).collect::<String>()
    };
    let off = |s: &mut FleetSession| s.offline_since = Some(NOW - HOUR);
    let moving = |s: &mut FleetSession| {
        s.info.moving = Some(packing());
    };
    assert_eq!(text(&off, true), text(&off, false));
    assert!(text(&moving, true).starts_with("moving → mini-2 · packing"));
    let mut a = flagged_app();
    a.handle_key(
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        Instant::now(),
    );
    assert!(row(&a, "device tests", 120).contains("ctrl+x again to remove"));
}

#[test]
fn flags_and_questions_share_one_order() {
    let mut a = flagged_app();
    let shift_up = KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT);
    let act = a.handle_key(shift_up, Instant::now());
    assert!(
        matches!(&act, Action::Reorder(c) if c.len() == 2),
        "{act:?}"
    );
    let text = screen(&a, 120, 60);
    let at = |name: &str| text.lines().position(|l| l.contains(name)).unwrap();
    assert!(at("device tests") < at("checkout-copy"), "{text}");
}

#[test]
fn what_never_reaches_the_terminal_as_a_control() {
    let mut a = flagged_app();
    with(&mut a, "device tests", |i| {
        i.needs_you = Some(flag("Plug in\u{1b}[2J the\niPhone", HOUR));
    });
    assert!(row(&a, "device tests", 120).contains("Plug in [2J the iPhone · still"));
    a.peek = true;
    assert!(screen(&a, 120, 60).contains("needs you: Plug in [2J the iPhone "));
}

#[test]
fn the_find_box_follows_the_group_and_knows_both_texts() {
    let a = flagged_app();
    let found = |text: &str| -> Vec<&str> {
        let f = Filter::parse(text);
        let all = a.snap.sessions.iter();
        all.filter(|s| f.matches(s))
            .map(|s| s.info.name.as_str())
            .collect()
    };
    for s in ["s:needs", "s:waiting", "s:input"] {
        assert!(found(s).contains(&"device tests"), "{s}");
    }
    assert!(!found("s:working").contains(&"device tests"));
    assert_eq!(found("your iphone"), ["device tests"]);
    assert_eq!(found("unit tests on the sim"), ["device tests"]);
}

#[test]
fn the_machines_view_counts_a_flag_as_waiting() {
    let mut a = flagged_app();
    let line = |a: &App| {
        let text = screen(a, 120, 60);
        let l = text.lines().find(|l| l.contains(" waiting · ")).unwrap();
        l.trim().to_owned()
    };
    a.mode = ViewMode::Machines;
    assert!(
        line(&a).starts_with("3 working · 1 waiting"),
        "{}",
        line(&a)
    );
    with(&mut a, "mock review", |i| i.needs_you = None);
    assert!(
        line(&a).starts_with("4 working · 0 waiting"),
        "{}",
        line(&a)
    );
}

fn peeked(a: &mut App, w: u16) -> String {
    a.peek = true;
    let text = screen(a, w, 50);
    let from = text.find('╭').expect("open");
    text[from..].to_owned()
}

#[test]
fn the_peek_leads_with_the_whole_flag() {
    let mut a = flagged_app();
    with(&mut a, "device tests", |i| {
        i.needs_you = Some(flag(LONG, 7 * HOUR));
        i.prs[0].title = "Device test lane".into();
    });
    let want = "\
╭──────────────────────────────────────────────────────────────────────────────╮
│ needs you: Unlock the iPhone, tap Trust on the dialog and keep it plugged in │
│ until the device tests have run on both devices                              │
│ waiting on 1 background shell · Running the unit tests on the simulator      │
│ #412 Device test lane                                                   open │
│                                                                              │
│ ❯ reply                                                                      │
╰──────────────────────────────────────────────────────────────────────────────╯
  enter to open · space to close · opt+d to dismiss · ctrl+x to remove";
    assert_eq!(peeked(&mut a, 80), want);
    let buf = rendered(&a, 80, 50);
    for text in ["needs you: Unlock", "until the device"] {
        let (x, y) = find(&buf, text);
        assert_eq!(buf[(x, y)].fg, AMBER, "{text}");
    }
    let (x, y) = find(&buf, "waiting on 1 background shell · Running the unit");
    assert_eq!(buf[(x, y)].fg, Color::Reset, "as before");

    on(&mut a, "mock review");
    let want = "\
╭──────────────────────────────────────────────────────────────────────────────╮
│ needs you: Send feedback on the cart mock                                    │
│ read from a waiting script                                                   │
│ waiting on 1 background shell                                                │
│                                                                              │
│ ❯ reply                                                                      │
╰──────────────────────────────────────────────────────────────────────────────╯
  enter to open · space to close · opt+d to dismiss · ctrl+x to remove";
    assert_eq!(peeked(&mut a, 80), want);
    let buf = rendered(&a, 80, 50);
    let (x, y) = find(&buf, "read from a waiting script");
    assert_eq!(buf[(x, y)].fg, GREY);

    with(&mut a, "push setup", |i| {
        i.needs = Some(
            "Which bundle id should the test build use? The store one, or a new one ending in \
             .test so both can be installed side by side?"
                .into(),
        );
        i.prs[0].title = "Push notifications for order updates".into();
    });
    on(&mut a, "push setup");
    let want = "\
╭──────────────────────────────────────────────────────────────────────────────╮
│ needs you: Add the APNs key to Bitwarden                                     │
│ Which bundle id should the test build use? The store one, or a new one       │
│ ending in .test so both can be installed side by side?                       │
│ #415 Push notifications for order updates                               open │
│                                                                              │
│ ❯ reply                                                                      │
╰──────────────────────────────────────────────────────────────────────────────╯
  enter to open · space to close · opt+d to dismiss · ctrl+x to remove";
    assert_eq!(peeked(&mut a, 80), want);
}

#[test]
fn dismissing_puts_it_back_under_working() {
    let mut a = flagged_app();
    let now = Instant::now();
    assert_eq!(opt_d(&mut a, now), Action::None);
    // It stays where it is for five seconds, whatever the cursor does.
    assert_eq!(group(&a, "device tests"), "Needs input");
    assert_eq!(
        row(&a, "device tests", 120),
        "❯ ✻ device tests      dismissed · opt+d to take it back                                                mini-1  #412   7h"
    );
    assert_eq!(colours(&a, "device tests", "dismissed").0, GREY);
    let text = screen(&a, 120, 42);
    assert!(
        text.contains(" · opt+d to take it back · ctrl+x to remove · ?"),
        "{text}"
    );
    press(&mut a, KeyCode::Down);
    let listed = a.snap.clone();
    a.set_snapshot(listed.clone());
    assert_eq!(a.held_due(now + Duration::from_millis(4900), false), []);
    let sent = a.held_due(now + secs(5), false);
    assert_eq!(dismissed_ids(&sent), [sid(&a, "device tests")]);
    assert_eq!(a.held_due(now + secs(6), false), [], "once");
    assert_eq!(group(&a, "device tests"), "Working");
    let r = row(&a, "device tests", 120);
    assert!(r.contains("Running the unit tests"), "{r}");
    // A report from before the server had it doesn't bring it back.
    a.set_snapshot(listed.clone());
    assert_eq!(group(&a, "device tests"), "Working");
    // What stands behind it shows at once.
    let mut behind = listed;
    behind.sessions[2].info.needs_you = Some(shell_flag("Unlock the iPad", HOUR));
    a.set_snapshot(behind);
    assert!(row(&a, "device tests", 120).contains("Unlock the iPad"));
}

#[test]
fn opt_d_again_brings_it_back_and_sends_nothing() {
    let mut a = flagged_app();
    let now = Instant::now();
    opt_d(&mut a, now);
    assert_eq!(opt_d(&mut a, now + secs(1)), Action::None);
    assert!(row(&a, "device tests", 120).contains(PHONE));
    assert_eq!(a.held_due(now + secs(60), true), []);
}

#[test]
fn quitting_or_opening_a_session_sends_it_at_once() {
    let mut a = flagged_app();
    let now = Instant::now();
    opt_d(&mut a, now);
    on(&mut a, "mock review");
    opt_d(&mut a, now);
    let ids = [sid(&a, "device tests"), sid(&a, "mock review")];
    assert_eq!(dismissed_ids(&a.held_due(now, true)), ids);
    assert_eq!(a.held_due(now, true), []);
}

#[test]
fn a_flag_that_went_or_changed_meanwhile_is_not_dismissed() {
    for to in [None, Some(flag("Unlock the iPad", MIN))] {
        let mut a = flagged_app();
        let now = Instant::now();
        opt_d(&mut a, now);
        with(&mut a, "device tests", |i| i.needs_you.clone_from(&to));
        assert_eq!(a.held_due(now + secs(9), true), [], "{to:?}");
        assert!(!row(&a, "device tests", 120).contains("dismissed"));
    }
    // It only stopped its other work: the same flag.
    let mut a = flagged_app();
    let now = Instant::now();
    opt_d(&mut a, now);
    with(&mut a, "device tests", |i| {
        i.needs_you.as_mut().unwrap().blocked = true;
    });
    assert_eq!(a.held_due(now + secs(9), false).len(), 1);
}

#[test]
fn a_dismissal_outlasts_a_snapshot_without_its_session() {
    let mut a = flagged_app();
    let now = Instant::now();
    let (all, id) = (a.snap.clone(), sid(&a, "device tests"));
    let mut without = all.clone();
    without.sessions.retain(|s| s.info.session_id != id);
    opt_d(&mut a, now);
    a.set_snapshot(without.clone());
    assert_eq!(
        a.held_due(now + secs(6), false),
        [],
        "nothing to send it to"
    );
    a.set_snapshot(all.clone());
    assert!(row(&a, "device tests", 120).contains("dismissed"));
    assert_eq!(dismissed_ids(&a.held_due(now + secs(7), false)), [id]);
    assert_eq!(a.held_due(now + secs(8), false), [], "once");
    // Given up 30 s after it was due.
    let mut a = flagged_app();
    opt_d(&mut a, now);
    a.set_snapshot(without);
    assert_eq!(a.held_due(now + secs(34), false), []);
    assert_eq!(a.dismissals.len(), 1);
    assert_eq!(a.held_due(now + secs(35), false), []);
    a.set_snapshot(all);
    assert!(row(&a, "device tests", 120).contains(PHONE));
    assert_eq!(a.held_due(now + secs(36), true), []);
}

#[test]
fn dismissing_a_row_with_text_of_its_own_is_said_below() {
    const NOTE: &str = "dismissed · opt+d to take it back";
    let said = |a: &App, now| a.status_now(now).map(|s| s.text.clone());
    let now = Instant::now();
    for offline in [true, false] {
        let mut a = flagged_app();
        let mut snap = a.snap.clone();
        let s = snap.sessions.iter_mut();
        let s = s.into_iter().find(|s| s.info.name == "device tests");
        let s = s.unwrap();
        if offline {
            s.offline_since = Some(NOW - HOUR);
        } else {
            s.info.moving = Some(packing());
        }
        a.set_snapshot(snap);
        on(&mut a, "device tests");
        opt_d(&mut a, now);
        assert!(!row(&a, "device tests", 120).contains("dismissed"));
        assert_eq!(said(&a, now).as_deref(), Some(NOTE), "offline: {offline}");
        assert!(screen(&a, 120, 60).contains(NOTE));
        opt_d(&mut a, now);
        assert_eq!(said(&a, now), None, "taken back");
        opt_d(&mut a, now);
        assert_eq!(a.held_due(now + secs(5), false).len(), 1);
        assert_eq!(said(&a, now + secs(5)), None, "too late for that");
    }
    // Elsewhere the row says it.
    let mut a = flagged_app();
    opt_d(&mut a, now);
    assert_eq!(said(&a, now), None);
}

#[test]
fn a_dismissal_the_server_did_not_take_is_said_after_quitting() {
    let mut a = flagged_app();
    let now = Instant::now();
    let since = |a: &App, name: &str| {
        let s = a.snap.sessions.iter().find(|s| s.info.name == name);
        s.unwrap().info.needs_you.as_ref().map(|f| f.since)
    };
    let of = |a: &App, name: &str| (sid(a, name), since(a, name));
    let names = ["device tests", "mock review", "push setup"];
    let [phone, mock, key] = names.map(|n| of(&a, n));
    // Refused while the view was up: its status line said so.
    opt_d(&mut a, now);
    a.held_due(now + secs(5), false);
    a.dismiss_answered(&phone.0, phone.1, Some("no room".into()), now);
    let status = a.status_now(now).unwrap();
    assert_eq!(status.text, "could not dismiss: no room");
    assert!(status.error);
    assert_eq!(group(&a, "device tests"), "Needs input");
    a.flags_quit();
    for name in names {
        on(&mut a, name);
        opt_d(&mut a, now);
    }
    assert_eq!(a.held_due(now, true).len(), 3);
    a.dismiss_answered(&phone.0, phone.1, Some("the disk is full".into()), now);
    a.dismiss_answered(&key.0, key.1, None, now);
    // Whatever the list shows by then.
    let mut snap = a.snap.clone();
    snap.sessions.retain(|s| s.info.session_id != mock.0);
    a.set_snapshot(snap);
    let want = [
        "pooltime: could not dismiss \"Plug in your iPhone\" of device tests: the disk is full",
        "pooltime: could not dismiss \"Send feedback on the cart mock\" of mock review: no answer \
         from the fleet server",
    ];
    assert_eq!(a.flags_unsent(), want);
}

#[test]
fn a_refused_dismissal_shows_the_flag_again() {
    let mut a = flagged_app();
    let now = Instant::now();
    opt_d(&mut a, now);
    a.held_due(now + secs(5), false);
    assert_eq!(group(&a, "device tests"), "Working");
    let id = sid(&a, "device tests");
    a.change_failed(&id);
    a.set_status("could not dismiss: no such thing here", true, now);
    assert_eq!(group(&a, "device tests"), "Needs input");
    let buf = rendered(&a, 120, 42);
    let (x, y) = find(&buf, "could not dismiss");
    assert_eq!(buf[(x, y)].fg, RED);
}

#[test]
fn opt_d_works_in_the_peek_and_types_nothing() {
    let mut a = flagged_app();
    press(&mut a, KeyCode::Char(' '));
    let foot = |a: &App, w| screen(a, w, 42).lines().last().unwrap().trim().to_owned();
    assert_eq!(
        foot(&a, 80),
        "enter to open · space to close · opt+d to dismiss · ctrl+x to remove"
    );
    for c in "It is in".chars() {
        press(&mut a, KeyCode::Char(c));
    }
    assert_eq!(
        foot(&a, 80),
        "enter to send · esc to close · opt+d to dismiss · ctrl+x to remove"
    );
    opt_d(&mut a, Instant::now());
    assert_eq!((a.peek, a.reply.text.as_str()), (true, "It is in"));
    assert_eq!(
        foot(&a, 80),
        "enter to send · esc to close · opt+d to take it back · ctrl+x to remove"
    );
    assert!(row(&a, "device tests", 120).contains("dismissed · opt+d"));
}

#[test]
fn opt_d_without_a_flag_says_why() {
    let mut a = flagged_app();
    for (name, want) in [
        (
            "map tiles",
            "map tiles isn't waiting on you: nothing to dismiss",
        ),
        (
            "checkout-copy",
            "checkout-copy is at a question: nothing to dismiss",
        ),
    ] {
        on(&mut a, name);
        assert_eq!(opt_d(&mut a, Instant::now()), Action::None);
        let said = a.status_now(Instant::now()).expect("says so");
        assert_eq!((said.text.as_str(), said.error), (want, false));
        a.status = None;
    }
    assert_eq!(a.held_due(Instant::now(), true), []);
    // ctrl+d does nothing still.
    on(&mut a, "device tests");
    let ctrl_d = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
    let before = screen(&a, 120, 42);
    assert_eq!(a.handle_key(ctrl_d, Instant::now()), Action::None);
    assert_eq!(screen(&a, 120, 42), before);
}

#[test]
fn the_dismiss_key_is_said_where_it_does_something() {
    let mut a = flagged_app();
    let foot = |a: &App, w| {
        let text = screen(a, w, 42);
        let l = text.lines().last().unwrap().trim().to_owned();
        l.split("  ").next().unwrap().to_owned()
    };
    let short = "enter to open · space to reply · opt+d to dismiss · ? for shortcuts";
    let whole = "enter to open · space to reply · opt+d to dismiss · ctrl+x to remove · ? for \
                 shortcuts";
    let moves = "enter to open · space to reply · opt+d to dismiss · ctrl+x to remove · ctrl+g to \
                 move · ? for shortcuts";
    assert_eq!(
        (foot(&a, 99).as_str(), foot(&a, 100).as_str()),
        (short, whole)
    );
    let mut snap = a.snap.clone();
    snap.server_capabilities = vec!["move".into()];
    a.set_snapshot(snap);
    for (w, want) in [(99, short), (109, whole), (110, moves)] {
        assert_eq!(foot(&a, w), want, "{w}");
    }
    on(&mut a, "map tiles");
    assert!(!foot(&a, 120).contains("opt+d"));
    a.help = true;
    assert!(screen(&a, 120, 42).contains("opt+d to dismiss"));
}

#[test]
fn the_group_of_a_flagged_row_is_its_section() {
    let a = flagged_app();
    let s = &a.snap.sessions[2];
    let needs = GroupKey::State(Group::NeedsInput);
    assert_eq!(section_key(s, ViewMode::State), needs);
}

/// A question that another session has on its board stands there, once.
#[test]
fn a_covered_question_is_on_the_other_sessions_line() {
    let mut a = flagged_app();
    let before = counts(&a.snap);
    let lead = crate::fleet::proto::With {
        name: "shop\u{1b} lead".into(),
        session: "lead".into(),
        pending: false,
    };
    with(&mut a, "push setup", |i| {
        i.needs_you = None;
        i.with = Some(lead.clone());
    });
    assert_eq!(group(&a, "push setup"), "Idle");
    let push = row(&a, "push setup", 120);
    assert!(push.contains(" → shop lead · Which bundle id"), "{push}");
    let after = counts(&a.snap);
    assert_eq!(
        (after.blocked, after.idle),
        (before.blocked - 1, before.idle + 1)
    );
    // On its way there.
    with(&mut a, "push setup", |i| {
        i.with.as_mut().unwrap().pending = true;
    });
    assert_eq!(group(&a, "push setup"), "Idle");
    let push = row(&a, "push setup", 120);
    assert!(
        push.contains(" shop lead first · Which bundle id"),
        "{push}"
    );
    // A flag that is not on that list asks for the owner all the same.
    with(&mut a, "push setup", |i| {
        i.needs_you = Some(flag(PHONE, HOUR));
    });
    assert_eq!(group(&a, "push setup"), "Needs input");
    let push = row(&a, "push setup", 120);
    assert!(
        push.contains(PHONE) && !push.contains("still working"),
        "{push}"
    );
    // A flag that is, on a session at work.
    with(&mut a, "map tiles", |i| i.with = Some(lead));
    assert_eq!(group(&a, "map tiles"), "Working");
    let tiles = row(&a, "map tiles", 120);
    assert!(tiles.contains(" → shop lead · Reading"), "{tiles}");
}

#[test]
fn a_session_with_questions_on_its_board_needs_you_once() {
    let mut a = flagged_app();
    let board = |waiting, live| {
        Some(crate::fleet::proto::SessionBoard {
            waiting,
            live,
            ..Default::default()
        })
    };
    with(&mut a, "map tiles", |i| i.board = board(7, true));
    assert_eq!(group(&a, "map tiles"), "Needs input");
    let tiles = row(&a, "map tiles", 120);
    assert!(tiles.contains(" 7 questions · Reading"), "{tiles}");
    let s = a.snap.sessions.iter().find(|s| s.info.name == "map tiles");
    assert!(!needs_owner(&s.unwrap().info), "no push: only the list");
    with(&mut a, "map tiles", |i| i.board = board(1, true));
    let tiles = row(&a, "map tiles", 120);
    assert!(tiles.contains(" 1 question · Reading"), "{tiles}");
    // Nobody keeps it any more, or nothing is open on it.
    for b in [board(7, false), board(0, true)] {
        with(&mut a, "map tiles", |i| i.board = b);
        assert_eq!(group(&a, "map tiles"), "Working");
        assert!(!row(&a, "map tiles", 120).contains("question"));
    }
}

#[test]
fn a_covered_dialog_reads_as_its_question_and_as_idle() {
    let mut a = flagged_app();
    let lead = |pending| {
        Some(crate::fleet::proto::With {
            name: "shop lead".into(),
            session: "lead".into(),
            pending,
        })
    };
    let ask = "answer: Which layout? (A / B)";
    for (had, status, want) in [
        (
            lead(false),
            Some(SessionStatus::Waiting),
            " → shop lead · Which layout? (A / B) ",
        ),
        (
            lead(true),
            Some(SessionStatus::Waiting),
            " shop lead first · Which layout? (A / B) ",
        ),
        // Its process may be gone.
        (lead(false), None, " → shop lead · Which layout? (A / B) "),
        // The owner's again.
        (
            None,
            Some(SessionStatus::Waiting),
            " answer: Which layout? (A / B) ",
        ),
    ] {
        let idle = had.is_some();
        with(&mut a, "push setup", |i| {
            i.needs_you = None;
            i.needs = Some(ask.into());
            i.status = status;
            i.with = had;
        });
        let push = row(&a, "push setup", 120);
        assert!(push.contains(want), "{push}");
        assert_eq!(push.trim_start().starts_with('◦'), idle, "{push}");
    }
}

/// Claude Code reads a wait into its last message; its own board says what it asks.
#[test]
fn a_guessed_wait_beside_a_live_board_goes_by_what_the_session_does() {
    use crate::fleet::proto::SessionBoard;
    use crate::fleet::view::model::{glyph, state_group, state_label, summary};
    let of = |kind: Option<ActivityKind>, live, waiting, needs: &str| {
        let mut s = sess("1", "lead", SessionState::Blocked, 1, "");
        s.info.needs = Some(needs.into());
        s.info.detail = Some("Sorting the answers".into());
        s.info.activity = kind.map(|kind| Activity {
            kind,
            ..Default::default()
        });
        s.info.board = Some(SessionBoard {
            live,
            waiting,
            ..Default::default()
        });
        s
    };
    let guess = "answer the question in that session";
    for (kind, group, label) in [
        (None, Group::Idle, "Idle"),
        (Some(ActivityKind::Idle), Group::Idle, "Idle"),
        (Some(ActivityKind::Scheduled), Group::Scheduled, "Scheduled"),
        (Some(ActivityKind::Background), Group::Working, "Working"),
        (Some(ActivityKind::Active), Group::Working, "Working"),
    ] {
        let s = of(kind, true, 0, guess);
        assert_eq!((state_group(&s.info), state_label(&s.info)), (group, label));
        assert!(summary(&s).ends_with("Sorting the answers"), "{kind:?}");
        let (one, next) = (glyph(&s.info, 0), glyph(&s.info, 1));
        assert_eq!(one != next, group == Group::Working, "{kind:?}");
    }
    let asked = of(None, true, 1, guess);
    assert_eq!(state_group(&asked.info), Group::NeedsInput);
    assert_eq!(summary(&asked), "1 question · Sorting the answers");
    // A stale board, a dialog, a prompt: as without a board.
    for (live, needs) in [
        (false, guess),
        (true, "answer: Which one? (A / B)"),
        (true, "approve Bash: ls"),
    ] {
        let s = of(None, live, 0, needs);
        assert_eq!(state_group(&s.info), Group::NeedsInput);
        assert_eq!(summary(&s), needs);
    }
    let mut up = of(None, true, 0, guess);
    up.info.needs_you = Some(flag(PHONE, MIN));
    assert_eq!(state_group(&up.info), Group::NeedsInput);
}

#[test]
fn a_cut_ends_at_the_note_about_a_board_rather_than_right_after_it() {
    use crate::fleet::view::model::truncate_after;
    let (note, text) = ("→ shop lead", "→ shop lead · Which layout?");
    for (width, want) in [
        (10, "→ shop le…"),
        (11, note),
        (12, note),
        (15, note),
        (16, "→ shop lead · W…"),
        (27, text),
    ] {
        assert_eq!(truncate_after(note, text, width), want, "{width}");
    }
    assert_eq!(truncate_after("", text, 15), "→ shop lead · …");
    assert_eq!(truncate_after(note, note, 11), note);
    // As the row has it, also where that starts with its state.
    let mut a = flagged_app();
    with(&mut a, "map tiles", |i| {
        i.board = Some(crate::fleet::proto::SessionBoard {
            waiting: 3,
            live: true,
            ..Default::default()
        });
    });
    for mode in [ViewMode::State, ViewMode::Folder] {
        a.mode = mode;
        let rows: Vec<String> = (50..110).map(|w| row(&a, "map tiles", w)).collect();
        assert!(rows.iter().any(|r| r.contains("3 questions  ")), "{mode:?}");
        for r in &rows {
            let nothing_after = r.contains("3 questions · …") || r.contains("3 questions…");
            assert!(!nothing_after, "{mode:?}: {r}");
        }
    }
}

/// A fleet server on loopback where machine `m1` has the working session `s1`, and a view of it.
async fn served() -> (
    tempfile::TempDir,
    std::sync::Arc<crate::fleet::server::FleetState>,
    Client,
) {
    use crate::fleet::proto::{MachineReport, PROTOCOL_VERSION, VERSION_HEADER};
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::{router, FleetState, Settings};
    let dir = tempfile::tempdir().unwrap();
    let auth = FleetAuth::open(&dir.path().join("fleet.db")).unwrap();
    let state = FleetState::new(auth, Settings::default());
    let token = |role, name| {
        let url = "https://fleet.example";
        let code = (state.auth).create_join_code(role, name, JOIN_TTL, url, CodeTrust::System);
        let code = JoinCode::decode(&code.unwrap()).unwrap().code;
        state.auth.redeem(&code).unwrap().0
    };
    let (machine, view) = (token(Role::Machine, "m1"), token(Role::View, "laptop"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let router = router(state.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let report = MachineReport {
        machine: "m1".into(),
        sessions: vec![SessionInfo {
            session_id: "s1".into(),
            name: "s1 work".into(),
            state: SessionState::Working,
            ..Default::default()
        }],
        ..Default::default()
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = (http.post(format!("{base}/fleet/v1/report")))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&machine)
        .json(&report)
        .send()
        .await
        .unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    (dir, state, at(base, view))
}

/// What the event loop does with a dismissal, and what comes back of it.
async fn dismiss(view: &Client, s: &FleetSession) -> Option<Msg> {
    let (tx, rx) = std::sync::mpsc::channel();
    let rt = tokio::runtime::Handle::current();
    // Quitting waits for it.
    let sent = send_dismissal(&rt.into(), view, &tx, s.clone());
    sent.await.unwrap();
    rx.try_recv().ok()
}

#[tokio::test]
async fn a_dismissed_flag_is_gone_from_the_server_and_a_refusal_is_said() {
    let (_dir, state, view) = served().await;
    state.raise_flag("s1", "Plug in the disk", false).unwrap();
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.set_snapshot(view.snapshot().await.unwrap());
    let group = |a: &App| {
        let text = screen(a, 100, 30);
        ["Needs input", "Working"].map(|g| text.contains(g))
    };
    assert_eq!(group(&a), [true, false]);
    let now = Instant::now();
    opt_d(&mut a, now);
    let mut sent = a.held_due(now, true).pop().unwrap();
    let taken = |m| matches!(m, Some(Msg::Dismissed { error: None, .. }));
    assert!(taken(dismiss(&view, &sent).await));
    a.set_snapshot(view.snapshot().await.unwrap());
    assert_eq!(group(&a), [false, true]);
    // One raised since is not the one it was for.
    state.raise_flag("s1", "Add the key", false).unwrap();
    assert!(taken(dismiss(&view, &sent).await));
    a.set_snapshot(view.snapshot().await.unwrap());
    assert_eq!(group(&a), [true, false]);
    sent.info.session_id = "s2".into();
    match dismiss(&view, &sent).await {
        Some(Msg::Dismissed {
            session_id,
            error: Some(why),
            ..
        }) => {
            assert_eq!(session_id, "s2");
            assert!(why.contains("no machine has that session"), "{why}");
        }
        _ => panic!("a refusal is said"),
    }
}
