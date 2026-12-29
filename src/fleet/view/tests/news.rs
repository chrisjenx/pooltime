//! What sessions told their owner, in the list and the peek.

use super::flags::{flag, flagged_fleet, sid};
use super::*;
use crate::fleet::proto::{Activity, ActivityKind, SessionNews};
use crate::fleet::view::app::Pointer;
use crate::fleet::view::model::{counts, Filter, ViewMode};
use crate::fleet::view::news::Up;
use crate::fleet::view::ui::{Hit, AMBER, GREY, LAVENDER};

const BUILD: &str = "The test build is on your phone, you can try it now";
const FIX: &str = "The fix is live, the 3 bookings it hit are corrected";
const LONG: &str =
    "The test build is on both devices; page 3 of the checklist: sign in first, then \
                    open the cart twice, then turn on airplane mode and pay";

fn news(text: &str, seen: bool) -> Option<SessionNews> {
    Some(SessionNews {
        text: text.into(),
        at: 7,
        seen,
    })
}

/// The fleet of the flags' tests, in which `told` have news, with the cursor on "device tests".
pub(super) fn news_app(told: &[(&str, &str)]) -> App {
    let mut a = App::new(Some("laptop".into()));
    a.connected = true;
    a.local_cc = Some("2.1.333 (Claude Code)".into());
    let mut snap = flagged_fleet();
    for (name, text) in told {
        named(&mut snap, name).news = news(text, false);
    }
    a.set_snapshot(snap);
    let id = sid(&a, "device tests");
    a.select(&RowId::session(&id));
    a
}

fn named<'a>(snap: &'a mut Snapshot, name: &str) -> &'a mut SessionInfo {
    let s = snap.sessions.iter_mut().find(|s| s.info.name == name);
    &mut s.expect(name).info
}

/// Row `name` (its lines, from its glyph to the text's end), at `w` columns.
fn row(a: &App, name: &str, w: u16) -> Vec<String> {
    let text = screen(a, w, 60);
    let is = |l: &&str| {
        let l = l.trim_start_matches('❯').trim_start();
        l.chars().skip(2).collect::<String>().starts_with(name)
    };
    let mut rows = text.lines().skip_while(|l| !is(l));
    let first = rows.next().unwrap_or_else(|| panic!("no {name}: {text}"));
    let more = rows.take_while(|l| l.starts_with("        ") && !l.trim().is_empty());
    std::iter::once(first)
        .chain(more)
        .map(str::to_owned)
        .collect()
}

/// The colour and weight at `text`, on the row of `name` or below it.
fn look(a: &App, w: u16, name: &str, text: &str) -> (Color, bool) {
    let buf = rendered(a, w, 60);
    let (_, y) = find(&buf, &format!(" {name} "));
    let (x, y) = find_below(&buf, text, y);
    let cell = &buf[(x, y)];
    (cell.fg, cell.modifier.contains(Modifier::BOLD))
}

fn up(a: &App, h: u16) -> Vec<Up> {
    let mut hit = Hit::default();
    let mut term = Terminal::new(TestBackend::new(80, h)).unwrap();
    term.draw(|f| hit = render(f, a, Instant::now(), NOW))
        .unwrap();
    hit.news
}

#[test]
fn the_list_with_news_reads_as_the_approved_picture() {
    let told = [("photo upload", BUILD), ("trip dates fix", FIX)];
    let a = news_app(&told);
    let want = r#"
 ▐▛███▛█   Claude Code fleet · pooltime vVERSION · Claude Code v2.1.333
▝▜██████▀  New sessions: any machine
 ▝▝   ▝▝   4 awaiting input · 2 news · 12 working · 1 idle · 4 completed · 4 automated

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
  ✻ photo upload      The test build is on your phone, you can try it now                              mini-1  #402  50m
  ✻ price rounding    waiting on 1 background shell · Checking every currency                          laptop         2h
  ✻ map tiles         Reading the tile cache                                                           mini-2        12m
  ✻ invoice export    Running the export against last month                                            mini-1  #398   4h
  ✻ dark mode         Fixing the contrast of the price tags                                            laptop  #407  35m
  ✻ onboarding copy   Rewriting the second screen                                                      mini-2        18m
  ✻ rate limiter      Load test at 200 requests a second                                               mini-1         1h
  ✻ cache warmup      waiting on 3 subagents                                                           mini-2         6m

  Completed
  ∙ tidy README       Shortened the install section to five steps                                      laptop  #395   2h
  ∙ trip dates fix    The fix is live, the 3 bookings it hit are corrected                             mini-1  #390   1d
  ∙ seo titles        Every product page has its own title                                             mini-2  #377   3d
  ∙ old invoices                                                                                       laptop         6d

  Idle
  ◦ analytics spike                                                                                    laptop         5h

  Automated 4 · 1 waiting · 3 working"#
        .replace("VERSION", env!("CARGO_PKG_VERSION"));
    let got = screen(&a, 120, 42);
    assert!(got.starts_with(&want), "{got}");

    let mut a = news_app(&told);
    a.width = 80;
    let got = screen(&a, 80, 50);
    let head = " ▝▝   ▝▝   4 awaiting input · 2 news · 12 working · 1 idle · 4 completed\n";
    assert!(got.contains(head), "what has no room is left out: {got}");
    let want = "
  ✻ flaky login test  Bisecting the login failure              mini-2         3h
  ✻ photo upload      The test build is on your phone, you     mini-1  #402  50m
                      can try it now
  ✻ price rounding    waiting on 1 background shell · Checki…  laptop         2h
";
    assert!(got.contains(want), "{got}");
}

#[test]
fn every_kind_of_row_says_its_news() {
    let half = "Half of the index is rebuilt, search works again";
    let android = "The Android half passed, 212 of 212";
    let cases: [(&str, &str, u16, &[&str]); 9] = [
        (
            "search index",
            half,
            120,
            &["waiting on 2 subagents · Half of the index is rebuilt, search works again"],
        ),
        (
            "search index",
            half,
            80,
            &[
                "waiting on 2 subagents · Half of the",
                "index is rebuilt, search works again",
            ],
        ),
        (
            "device tests",
            android,
            80,
            &["Plug in your iPhone · still working", android],
        ),
        (
            "checkout-copy",
            BUILD,
            80,
            &[
                "Which line should the empty cart show?…",
                "The test build is on your phone, you c…",
            ],
        ),
        (
            "photo upload",
            LONG,
            120,
            &[
                "The test build is on both devices; page 3 of the checklist: sign in first, then",
                "open the cart twice, then turn on airplane mode and pay",
            ],
        ),
        (
            "photo upload",
            LONG,
            80,
            &[
                "The test build is on both devices; page",
                "3 of the checklist: sign in first, the…",
            ],
        ),
        ("analytics spike", "Done", 80, &["Done"]),
        // Another session's words never reach the terminal as a control.
        ("map tiles", "one\u{1b}[2J\ntwo", 80, &["one [2J two"]),
        (
            "price rounding",
            "Supercalifragilistic",
            80,
            &["waiting on 1 background shell", "Supercalifragilistic"],
        ),
    ];
    for (name, text, w, want) in cases {
        let a = news_app(&[(name, text)]);
        let got = row(&a, name, w);
        assert_eq!(got.len(), want.len(), "{name} at {w}: {got:#?}");
        for (got, want) in got.iter().zip(want) {
            let at: String = got.chars().skip(22).collect();
            let rest = at
                .strip_prefix(want)
                .unwrap_or_else(|| panic!("{name} at {w}: {got}"));
            assert!(
                rest.is_empty() || rest.starts_with("  "),
                "{name} at {w}: {got}"
            );
        }
        // Its machine and age stay on the first.
        assert!(
            got[0].contains("mini-") || got[0].contains("laptop"),
            "{got:?}"
        );
        assert!(
            matches!(look(&a, w, name, name), (_, true)),
            "{name}'s name is bold"
        );
        let last: Vec<char> = want[want.len() - 1].chars().collect();
        let tail: String = last[last.len().saturating_sub(16)..].iter().collect();
        assert_eq!(look(&a, w, name, &tail), (Color::Reset, false), "{name}");
    }
}

#[test]
fn unseen_news_is_bright_and_seen_news_grey_on_one_line() {
    let mut a = news_app(&[
        ("photo upload", LONG),
        ("device tests", BUILD),
        ("search index", BUILD),
    ]);
    assert_eq!(look(&a, 120, "photo upload", "photo"), (Color::Reset, true));
    assert_eq!(
        look(&a, 120, "photo upload", "The test"),
        (Color::Reset, false)
    );
    assert_eq!(look(&a, 120, "search index", "waiting on"), (GREY, false));
    assert_eq!(
        look(&a, 120, "search index", "The test"),
        (Color::Reset, false)
    );
    // The selected row keeps its colour, and what it needs you for its own line.
    assert_eq!(look(&a, 120, "device tests", "device"), (LAVENDER, true));
    assert_eq!(look(&a, 120, "device tests", "Plug in"), (GREY, false));
    assert_eq!(
        look(&a, 120, "device tests", "The test"),
        (Color::Reset, false)
    );
    let mut snap = a.snap.clone();
    for name in ["photo upload", "device tests", "search index"] {
        named(&mut snap, name).news.as_mut().unwrap().seen = true;
    }
    a.set_snapshot(snap);
    let got = row(&a, "photo upload", 80);
    assert_eq!(got.len(), 1);
    assert!(
        got[0].contains("  The test build is on both devices; pag…  mini-1"),
        "{got:?}"
    );
    assert_eq!(look(&a, 80, "photo upload", "photo"), (GREY, false));
    assert_eq!(look(&a, 80, "photo upload", "The test"), (GREY, false));
    assert_eq!(look(&a, 80, "device tests", "device"), (LAVENDER, false));
    assert_eq!(row(&a, "device tests", 80).len(), 1);
    let index = row(&a, "search index", 80);
    assert!(
        index[0].contains("waiting on 2 subagents · The test buil…"),
        "{index:?}"
    );
    assert!(!screen(&a, 120, 42).contains(" news"));
}

#[test]
fn what_a_row_says_of_its_own_stays_above_the_news() {
    // Offline, moving, about to be removed and a flag outside Needs input.
    let mut a = news_app(&[
        ("map tiles", BUILD),
        ("release notes", BUILD),
        ("dark mode", BUILD),
    ]);
    let mut snap = a.snap.clone();
    let s = snap
        .sessions
        .iter_mut()
        .find(|s| s.info.name == "map tiles");
    s.unwrap().offline_since = Some(NOW - 60_000);
    named(&mut snap, "release notes").needs_you = Some(flag("Plug in your iPhone", 60_000));
    a.set_snapshot(snap);
    let id = sid(&a, "dark mode");
    a.select(&RowId::session(&id));
    a.handle_key(
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        Instant::now(),
    );
    for (name, says) in [
        ("map tiles", "mini-2 is back: reconnecting…"),
        ("release notes", "needs you: Plug in your iPhone"),
        ("dark mode", "ctrl+x again to remove"),
    ] {
        let got = row(&a, name, 120);
        assert!(got[0].contains(says), "{got:?}");
        assert_eq!(got[1].trim(), BUILD, "{name}");
    }
    assert_eq!(look(&a, 120, "release notes", "needs you").0, AMBER);
}

#[test]
fn idle_is_said_once() {
    let mut a = news_app(&[]);
    assert!(!row(&a, "analytics spike", 120)[0].contains("idle"));
    // Where no header says it, the row does.
    let mut snap = a.snap.clone();
    named(&mut snap, "analytics spike").pinned = true;
    a.set_snapshot(snap);
    assert!(row(&a, "analytics spike", 120)[0].contains("  idle  "));
    a.mode = ViewMode::Folder;
    let mut snap = a.snap.clone();
    named(&mut snap, "analytics spike").pinned = false;
    named(&mut snap, "price rounding").news = news(BUILD, false);
    a.set_snapshot(snap);
    assert!(row(&a, "analytics spike", 120)[0].contains("  Idle · idle  "));
    let folder = row(&a, "price rounding", 120).join("\n");
    let want = format!("Working · waiting on 1 background shell · {BUILD}");
    assert!(folder.contains(&want[..60]), "{folder}");
    let mut snap = a.snap.clone();
    named(&mut snap, "analytics spike").news = news(BUILD, false);
    a.set_snapshot(snap);
    let idle = row(&a, "analytics spike", 120);
    assert!(idle[0].contains(&format!("  Idle · {BUILD}")), "{idle:?}");
}

#[test]
fn news_counts_sessions_whatever_else_they_are_and_can_be_found() {
    let mut a = news_app(&[("device tests", BUILD), ("tidy README", FIX)]);
    assert_eq!(counts(&a.snap).news, 2);
    assert_eq!(counts(&a.snap).blocked, 4, "the others count as before");
    let head = |a: &App| screen(a, 120, 42).lines().nth(3).unwrap().to_owned();
    assert!(head(&a).contains("4 awaiting input · 2 news · 12 working"));
    assert_eq!(
        look(&a, 120, "Claude Code fleet", "2 news"),
        (Color::Reset, true)
    );
    assert_eq!(
        look(&a, 120, "Claude Code fleet", "12 working"),
        (GREY, false)
    );
    // Narrower and narrower: whole counts go from the end, the news last but one.
    for (w, want) in [
        (
            74,
            "4 awaiting input · 2 news · 12 working · 1 idle · 4 completed",
        ),
        (71, "4 awaiting input · 2 news · 12 working · 1 idle"),
        (40, "4 awaiting input · 2 news"),
        (30, "4 awaiting input"),
    ] {
        let line = screen(&a, w, 42).lines().nth(3).unwrap().to_owned();
        assert!(line.ends_with(want), "{w}: {line}");
    }
    let f = Filter::parse("bookings it hit");
    assert_eq!(a.snap.sessions.iter().filter(|s| f.matches(s)).count(), 1);
    a.set_snapshot(flagged_fleet());
    assert!(!head(&a).contains("news"));
}

#[test]
fn both_lines_are_the_row_and_stay_in_view() {
    let mut a = news_app(&[("photo upload", LONG), ("cache warmup", LONG)]);
    let id = RowId::session(sid(&a, "photo upload"));
    let hit = |a: &App| {
        let mut hit = Hit::default();
        let mut term = Terminal::new(TestBackend::new(80, 60)).unwrap();
        term.draw(|f| hit = render(f, a, Instant::now(), NOW))
            .unwrap();
        (hit, term.backend().buffer().clone())
    };
    let (h, buf) = hit(&a);
    let (_, y) = find(&buf, "photo upload");
    assert_eq!(h.at(30, y), Pointer::Row(id.clone()));
    assert_eq!(h.at(30, y + 1), Pointer::Row(id.clone()));
    assert_ne!(h.at(30, y + 2), Pointer::Row(id.clone()));
    a.hover = Some(id);
    let (_, buf) = hit(&a);
    let lit = buf[(30, y)].bg;
    assert_ne!(lit, Color::Reset);
    assert_eq!(
        (buf[(30, y + 1)].bg, buf[(30, y + 2)].bg),
        (lit, Color::Reset)
    );
    // On every size of screen.
    let id = sid(&a, "cache warmup");
    a.select(&RowId::session(&id));
    for h in 14..50 {
        let text = screen(&a, 80, h);
        assert!(text.contains("❯ ✻ cache warmup"), "{h}: {text}");
        assert!(text.contains("is on both devices; page 3"), "{h}: {text}");
    }
}

#[test]
fn news_whole_on_screen_is_seen_by_a_key_and_cut_news_only_in_the_peek() {
    let mut a = news_app(&[("photo upload", BUILD), ("device tests", LONG)]);
    let (photo, tests) = (sid(&a, "photo upload"), sid(&a, "device tests"));
    let is = |id: &str, whole| Up {
        id: id.into(),
        at: 7,
        whole,
    };
    assert_eq!(up(&a, 60), [is(&tests, false), is(&photo, true)]);
    // Below the end of the screen, or half of it: not on it.
    let first = |a: &App, h| up(a, h).iter().any(|u| u.id == photo);
    let heights: Vec<bool> = (14..60).map(|h| first(&a, h)).collect();
    assert!(heights.windows(2).all(|w| w[0] <= w[1]) && !heights[0]);
    for h in 14..60 {
        let both = screen(&a, 80, h).contains("                      can try it now");
        assert_eq!(first(&a, h), both, "{h}");
    }
    let t = Instant::now();
    a.reading.drawn(&up(&a, 60), t);
    a.news_key(t + Duration::from_secs(4));
    assert_eq!(counts(&a.snap).news, 2);
    a.news_key(t + Duration::from_secs(5));
    assert_eq!(counts(&a.snap).news, 1, "at once");
    assert_eq!(look(&a, 80, "photo upload", "photo"), (GREY, false));
    // And whatever the fleet's list says until the server heard of it.
    let mut stale = flagged_fleet();
    named(&mut stale, "photo upload").news = news(BUILD, false);
    named(&mut stale, "device tests").news = news(LONG, false);
    a.set_snapshot(stale);
    assert_eq!(counts(&a.snap).news, 1);

    a.peek = true;
    let peek = screen(&a, 80, 60);
    assert!(
        peek.contains("open the cart twice, then turn on airplane mode and pay"),
        "{peek}"
    );
    assert!(
        peek.contains("Running the unit tests on the simulator"),
        "{peek}"
    );
    let buf = rendered(&a, 80, 60);
    let colour = |text: &str| {
        let (x, y) = find_below(&buf, text, 35);
        buf[(x, y)].fg
    };
    let doing = colour("Running the unit tests on the simulator");
    assert_eq!((colour("twice, then"), doing), (Color::Reset, GREY));
    let t = t + Duration::from_secs(10);
    a.reading.drawn(&up(&a, 60), t);
    a.news_key(t + Duration::from_secs(5));
    assert_eq!(counts(&a.snap).news, 0);
}

#[test]
fn a_key_at_the_list_says_it_was_read_and_the_mouse_or_a_window_left_doesnt() {
    use crossterm::event::{Event, KeyEventKind, MouseEvent, MouseEventKind};
    let size = ratatui::layout::Rect::new(0, 0, 80, 60);
    let key = |kind| {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            KeyModifiers::NONE,
            kind,
        ))
    };
    let wheel = Event::Mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 3,
        row: 20,
        modifiers: KeyModifiers::NONE,
    });
    for (ev, unseen) in [
        (key(KeyEventKind::Press), 0),
        (key(KeyEventKind::Release), 1),
        (wheel, 1),
        (Event::Paste("x".into()), 0),
        (Event::FocusLost, 1),
    ] {
        let mut a = news_app(&[("photo upload", BUILD)]);
        let t = Instant::now();
        a.reading.drawn(&up(&a, 60), t);
        let mut hit = Hit::default();
        let later = t + Duration::from_secs(6);
        crate::fleet::view::act_on(&mut a, ev.clone(), &mut hit, size, &mut false, later);
        assert_eq!(counts(&a.snap).news, unseen, "{ev:?}");
    }
}

#[test]
fn a_scheduled_sessions_news_says_when_it_wakes() {
    let mut a = news_app(&[("map tiles", "All links work")]);
    let mut snap = a.snap.clone();
    named(&mut snap, "map tiles").activity = Some(Activity {
        kind: ActivityKind::Scheduled,
        label: "next wake-up daily 08:17".into(),
        ..Default::default()
    });
    a.set_snapshot(snap);
    let got = row(&a, "map tiles", 120);
    assert!(
        got[0].contains("next wake-up daily 08:17 · All links work"),
        "{got:?}"
    );
}
