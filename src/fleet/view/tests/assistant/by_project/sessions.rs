//! Every session of a project is on its page, once, and can be written to from there whatever it
//! does: working, done, failed, stopped, idle.

use super::*;

use crate::fleet::proto::{Activity, ActivityKind};
use crate::fleet::view::ui::{AMBER, GREY, RED};
use crate::fleet::view::{coalesce, drain, newest, Msg};

pub(super) const MIN: u64 = 60_000;

/// A session of the shop that stopped `min` minutes ago and said `last`.
pub(super) fn over(name: &str, state: SessionState, min: u64, last: &str) -> FleetSession {
    let mut s = done_session(&format!("s-{name}"), vec![], None);
    s.info.name = name.into();
    s.info.project = SHOP.into();
    s.info.state = state;
    s.info.finished_at = Some(NOW - min * MIN);
    s.info.created_at = Some(NOW - (min + 60) * MIN);
    s.info.detail = (!last.is_empty()).then(|| last.to_owned());
    s
}

pub(super) fn done(name: &str, min: u64) -> FleetSession {
    over(name, SessionState::Done, min, "All of it is done.")
}

pub(super) fn busy(name: &str) -> FleetSession {
    let mut s = done(name, 0);
    s.info.state = SessionState::Working;
    s.info.status = Some(SessionStatus::Busy);
    s
}

pub(super) fn asks(name: &str, question: &str) -> FleetSession {
    let mut s = done(name, 0);
    s.info.state = SessionState::Blocked;
    s.info.needs = Some(question.into());
    s
}

fn quiet(name: &str, min: u64, kind: ActivityKind, label: &str, last: &str) -> FleetSession {
    let mut s = over(name, SessionState::Working, min, last);
    s.info.status = Some(SessionStatus::Idle);
    s.info.activity = Some(Activity {
        kind,
        label: label.into(),
        since: Some(NOW - min * MIN),
        ..Default::default()
    });
    s
}

/// The page of the shop with one decision and these sessions.
pub(super) fn page(sessions: Vec<FleetSession>) -> App {
    paged(open_app(sessions, vec![ask(1, "one", "A?")], vec![]))
}

/// The cursor on what `row` is part of, with the section it is in open.
pub(super) fn go(a: &mut App, row: &str) {
    for _ in 0..60 {
        if at(a, row) {
            return;
        }
        if at(a, "▸") {
            later(a, KeyCode::Right);
        } else {
            later(a, KeyCode::Down);
        }
        if at(a, row) {
            return;
        }
    }
    panic!("{row}: {}", screen(a, 120, 60));
}

/// Whether the cursor is on `row`: a heading by its name, a session by its own row.
fn at(a: &App, row: &str) -> bool {
    let heads = ["Working", "Other sessions", "To check", "▸"];
    let lead = match heads.iter().any(|h| row.starts_with(h)) {
        true => "❯ ",
        false => "❯   ",
    };
    let lines = lines_of(a, 120, 60);
    lines.iter().any(|l| {
        l.strip_prefix(lead)
            .is_some_and(|l| !l.starts_with("/ ") && l.contains(row))
    })
}

pub(super) fn line(a: &App, w: u16, h: u16, text: &str) -> String {
    let lines = lines_of(a, w, h);
    lines[row_with(&lines, text)].clone()
}

/// The first words of the rows under heading `name`, at 120 columns.
pub(super) fn under(a: &App, name: &str) -> Vec<String> {
    let lines = lines_of(a, 120, 60);
    let top = row_with(&lines, name);
    (lines[top + 1..].iter())
        .take_while(|l| !l.is_empty())
        .filter(|l| l.starts_with("    ") || l.starts_with("❯   "))
        .map(|l| l.chars().skip(4).take(33).collect::<String>())
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Each session the header counts has one row or one decision; automated and offline ones none.
#[test]
fn every_session_is_on_the_page_once() {
    let mut auto = done("robot", 5);
    auto.info.automated = Some(Default::default());
    let mut off = done("away", 5);
    off.offline_since = Some(NOW);
    let mut elsewhere = done("blog-post", 5);
    elsewhere.info.project = "o/blog".into();
    let sessions = vec![
        busy("busy-one"),
        done("done-one", 3),
        over("failed-one", SessionState::Failed, 4, "Gave up"),
        over("stopped-one", SessionState::Stopped, 5, ""),
        quiet("idle-one", 6, ActivityKind::Idle, "idle", "Waiting"),
        quiet("later-one", 7, ActivityKind::Scheduled, "next wake-up", ""),
        asks("asks-one", "Which port?"),
        done("decides", 8),
        done("left-open", 9),
        auto,
        off,
        elsewhere,
    ];
    let mut check = stall_item(9, "s-left-open", "loose_end");
    check["project"] = json!(SHOP);
    let mut decides = ask(1, "decides", "A?");
    decides["session_id"] = json!("s-decides");
    let mut a = paged(open_app(sessions, vec![decides], vec![check]));
    let facts = line(&a, 120, 60, " Sessions  ");
    assert!(facts.starts_with(" Sessions  9:"), "{facts}");
    for s in ["Working  1 ▸", "Other sessions  6 ▸", "To check  1 ▸"] {
        go(&mut a, s);
        later(&mut a, KeyCode::Right);
    }
    let text = screen(&a, 120, 60);
    for name in [
        "busy-one",
        "done-one",
        "failed-one",
        "stopped-one",
        "idle-one",
        "later-one",
        "asks-one",
        "decides",
        // The one to check, by what it did.
        "Asked you a question",
    ] {
        assert_eq!(text.matches(name).count(), 1, "{name}: {text}");
    }
    for name in ["robot", "away", "blog-post", "left-open"] {
        assert!(!text.contains(name), "{name}: {text}");
    }
    // One that asks first, then the one that stopped last.
    assert_eq!(
        under(&a, "Other sessions"),
        [
            "asks-one",
            "done-one",
            "failed-one",
            "stopped-one",
            "idle-one",
            "later-one"
        ]
    );
    assert_eq!(under(&a, " Working  1"), ["busy-one"]);
}

/// What is counted for the owner is decisions: sessions that ended change none of it.
#[test]
fn other_sessions_add_nothing_to_what_needs_the_owner() {
    let counts = |more: Vec<FleetSession>| {
        let mut all = vec![busy("busy-one")];
        all.extend(more);
        let mut a = open_app(all, vec![ready(1, "one", "A?", "West")], vec![]);
        let first = lines_of(&a, 120, 40);
        let first = first[row_with(&first, "shop-app")].clone();
        a = paged(a);
        let head = line(&a, 80, 24, " acme/shop-app · ");
        let wide = line(&a, 120, 40, " acme/shop-app · ");
        let oldest = wide.split(" · ").last().unwrap().to_owned();
        (first.split("  ").next().unwrap().to_owned(), head, oldest)
    };
    let more = vec![done("a", 9000), asks("b", "Which?"), done("c", 1)];
    assert_eq!(counts(vec![]), counts(more));
}

#[test]
fn the_rest_shows_eight_and_the_older_ones_on_a_key() {
    let mut all: Vec<_> = (1..=12).map(|n| done(&format!("w{n:02}"), n)).collect();
    let mut old = asks("old-ask", "Which port?");
    old.info.created_at = Some(NOW - 9000 * MIN);
    all.push(old);
    let mut a = page(all);
    go(&mut a, "Other sessions  13");
    later(&mut a, KeyCode::Right);
    let eight = ["old-ask", "w01", "w02", "w03", "w04", "w05", "w06", "w07"];
    let mut want = eight.map(str::to_owned).to_vec();
    want.push("5 older ▸".into());
    assert_eq!(under(&a, "Other sessions  13 ▾"), want);
    go(&mut a, "5 older ▸");
    assert!(footer(&a).starts_with("→ show them"), "{}", footer(&a));
    later(&mut a, KeyCode::Right);
    // On the first of them, and all are there until the page closes.
    assert!(at(&a, "w08"));
    let rows = under(&a, "Other sessions  13 ▾");
    assert_eq!((rows.len(), rows[12].as_str()), (13, "w12"));
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Enter);
    go(&mut a, "Other sessions  13");
    later(&mut a, KeyCode::Right);
    assert_eq!(under(&a, "Other sessions  13 ▾"), want);
}

/// A row with the owner's words, and the row under the cursor, are never behind `older`.
#[test]
fn the_cut_leaves_out_no_row_that_is_in_use() {
    let all = || (1..=12).map(|n| done(&format!("w{n:02}"), n)).collect();
    let mut a = page(all());
    go(&mut a, "4 older ▸");
    later(&mut a, KeyCode::Right);
    go(&mut a, "w11");
    say_here(&mut a, "one more thing");
    // Closed and open again, the row with the words is there.
    press(&mut a, KeyCode::Esc);
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Enter);
    go(&mut a, "Other sessions  12");
    later(&mut a, KeyCode::Right);
    let rows = under(&a, "Other sessions  12 ▾");
    assert_eq!(rows[8..], ["w11", "3 older ▸"], "{rows:?}");
    // Newer ones push the row the cursor is on past the eighth: it stays.
    let mut a = page(all());
    go(&mut a, "w08");
    let mut snap = a.snap.clone();
    for n in 1..=3 {
        snap.sessions.push(done(&format!("new{n}"), 0));
    }
    a.set_snapshot(snap);
    assert!(at(&a, "w08"));
    let rows = under(&a, "Other sessions  15 ▾");
    assert_eq!(rows[7..], ["w05", "w08", "6 older ▸"], "{rows:?}");
}

/// The `older` line goes with the rows behind it: the cursor is on the heading, not on nothing.
#[test]
fn the_cursor_never_stays_on_an_older_line_that_went() {
    let mut a = page((1..=9).map(|n| done(&format!("w{n}"), n)).collect());
    go(&mut a, "1 older ▸");
    let mut snap = a.snap.clone();
    snap.sessions.retain(|s| s.info.name != "w9");
    a.set_snapshot(snap);
    reread(&mut a, vec![ask(1, "one", "A?")]);
    assert!(at(&a, "Other sessions  8 ▾"), "{}", screen(&a, 120, 60));
}

pub(super) fn say_here(a: &mut App, text: &str) {
    ch(a, ' ');
    type_text(a, text);
}

fn reread(a: &mut App, needs: Vec<Value>) {
    load(a, overview(needs, vec![], vec![]), vec![]);
}

#[test]
fn a_folded_section_says_who_is_in_it() {
    let mut all: Vec<_> = (1..=7)
        .map(|n| done(&format!("session-number-{n}"), n))
        .collect();
    all.push(asks("staging-port", "Which?"));
    all.push(busy("payment-step"));
    let a = page(all);
    assert_eq!(
        line(&a, 80, 24, " Working  "),
        " Working  1 ▸  payment-step"
    );
    assert_eq!(
        line(&a, 80, 24, " Other sessions  "),
        " Other sessions  8 ▸  staging-port · session-number-1 · session-number-2 · +5"
    );
    assert_eq!(
        line(&a, 120, 40, " Other sessions  "),
        " Other sessions  8 ▸  staging-port · session-number-1 · session-number-2 · session-number-3 · session-number-4 · +3"
    );
    let buf = rendered(&a, 120, 40);
    let lines = lines_of(&a, 120, 40);
    let y = row_with(&lines, " Other sessions  ") as u16;
    let x = |t: &str| {
        lines[y as usize]
            .find(t)
            .map(|b| lines[y as usize][..b].chars().count())
    };
    let color = |t: &str| buf[(x(t).unwrap() as u16, y)].fg;
    assert_eq!(color("staging-port"), AMBER);
    assert_eq!(color("session-number-1"), GREY);
    // One name too long for the line is cut, never the count.
    let long = "a-name-that-goes-on-".repeat(6);
    let a = page(vec![done(&long, 1), done("two", 2)]);
    for (w, h) in [(80, 24), (50, 24)] {
        let l = line(&a, w, h, " Other sessions  ");
        assert!(l.contains("a-name") && l.contains('…'), "{l}");
        assert!(l.ends_with("two") || l.ends_with(" · +1"), "{l}");
    }
}

/// What each kind of session says, and in which colour it starts.
#[test]
fn a_session_says_how_it_ended() {
    let cases = [
        (done("x", 5), "All of it is done.", GREY),
        (over("x", SessionState::Done, 5, ""), "done", GREY),
        (
            over("x", SessionState::Failed, 5, "Gave up"),
            "failed · Gave up",
            RED,
        ),
        (over("x", SessionState::Failed, 5, ""), "failed", RED),
        (
            over("x", SessionState::Stopped, 5, "Half way"),
            "stopped · Half way",
            GREY,
        ),
        (over("x", SessionState::Stopped, 5, ""), "stopped", GREY),
        (
            quiet("x", 5, ActivityKind::Idle, "idle", "Waiting for it"),
            "idle · Waiting for it",
            GREY,
        ),
        (
            quiet(
                "x",
                5,
                ActivityKind::Scheduled,
                "next wake-up Mon 08:00",
                "Sent it",
            ),
            "next wake-up Mon 08:00 · Sent it",
            GREY,
        ),
        (
            asks("x", "Which port\ndoes staging use?"),
            "asks · Which port does staging use?",
            AMBER,
        ),
    ];
    for (mut s, says, color) in cases {
        s.info.name = "only-one".into();
        let mut a = page(vec![s]);
        go(&mut a, "only-one");
        let lines = lines_of(&a, 120, 40);
        let y = row_with(&lines, "❯   only-one");
        let said: String = lines[y].chars().skip(38).collect();
        assert_eq!(said.split("   ").next(), Some(says));
        assert_eq!(rendered(&a, 120, 40)[(38, y as u16)].fg, color, "{says}");
    }
}

/// Under the cursor what a session said goes on under its row, three lines at most.
#[test]
fn a_long_last_line_is_read_under_the_cursor() {
    let last = "Reindexed 1,204 products. The report is in docs/search.md.";
    let mut a = page(vec![
        over("search-index", SessionState::Done, 18, last),
        over("chatty", SessionState::Failed, 20, &"word and ".repeat(40)),
    ]);
    go(&mut a, "search-index");
    let lines = lines_of(&a, 80, 24);
    let y = row_with(&lines, "search-index");
    let pad = " ".repeat(38);
    assert!(lines[y].contains("Reindexed 1,204 products. The report"));
    assert!(lines[y].ends_with("  18m"), "{}", lines[y]);
    assert_eq!(lines[y + 1], format!("{pad}is in docs/search.md."));
    let other = &lines[y + 2];
    assert!(other.contains("chatty") && other.contains('…'), "{other}");
    go(&mut a, "chatty");
    for (w, h) in [(80, 24), (120, 40)] {
        let lines = lines_of(&a, w, h);
        let y = row_with(&lines, "❯   chatty");
        assert!(lines[y].contains("failed · word and"));
        assert!(lines[y + 1].starts_with(&format!("{pad}word")) || lines[y + 1].contains("and"));
        assert!(lines[y + 2].starts_with(&pad) && lines[y + 2].ends_with('…'));
        assert!(!lines[y + 3].contains("word"), "{}", lines[y + 3]);
    }
}

/// Words to a session that ended go like those to one that works: held, taken back, kept.
#[test]
fn a_session_that_ended_is_answered_from_its_row() {
    for s in [
        done("the-one", 5),
        over("the-one", SessionState::Failed, 5, "Gave up"),
        over("the-one", SessionState::Stopped, 5, ""),
        quiet("the-one", 5, ActivityKind::Idle, "idle", ""),
        asks("the-one", "Which?"),
    ] {
        let mut a = page(vec![s]);
        go(&mut a, "the-one");
        say_here(&mut a, "delete the old rows");
        assert!(footer(&a).starts_with("enter send to the-one"));
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        assert!(!a.assistant.confirming(), "typed words are not screened");
        assert!(line(&a, 120, 40, "the-one").contains("sends in"));
        // Back for the whole of the 5 seconds.
        later(&mut a, KeyCode::Char('u'));
        assert_eq!(a.assistant.reply_text(), "delete the old rows");
        // Off the page and on it again, they are on its row.
        press(&mut a, KeyCode::Esc);
        press(&mut a, KeyCode::Left);
        press(&mut a, KeyCode::Enter);
        go(&mut a, "the-one");
        assert_eq!(a.assistant.reply_text(), "delete the old rows");
        assert_eq!(later(&mut a, KeyCode::Enter), Action::None);
        let sent = held_out(&mut a);
        let [Action::AssistantSay {
            session_id, text, ..
        }] = &sent[..]
        else {
            panic!("{sent:?}");
        };
        assert_eq!(
            (session_id.as_str(), text.as_str()),
            ("s-the-one", "delete the old rows")
        );
    }
}

/// Words too long for the row are whole under it, and said once.
#[test]
fn held_words_are_whole_under_the_row_they_have_no_room_on() {
    let words = "also index the blog posts, and say how long a full run of the index takes";
    let mut a = page(vec![done("search-index", 18), done("two", 20)]);
    go(&mut a, "search-index");
    say_here(&mut a, words);
    later(&mut a, KeyCode::Enter);
    for (w, h, undo) in [(80, 24, "s · u undo"), (120, 40, "s · u take it back")] {
        let lines = lines_of(&a, w, h);
        let y = row_with(&lines, "❯   search-index");
        let said = &lines[y][lines[y].find("sends in").unwrap()..];
        assert!(said.contains(undo) && said.ends_with("  18m"), "{said}");
        assert!(!lines[y].contains("you said"));
        let text = screen(&a, w, h);
        assert_eq!(text.matches("you said").count(), 1, "{text}");
        assert!(lines[y + 1].starts_with("    you said   also index the blog"));
        let all = format!("{} {}", lines[y + 1].trim(), lines[y + 2].trim());
        assert!(all.contains(words), "{all}");
    }
    // Off it, the row alone has as much of them as fits, and `u` still.
    later(&mut a, KeyCode::Down);
    let l = line(&a, 80, 24, "search-index");
    assert!(
        l.contains("you said \"also") && l.ends_with("u undo"),
        "{l}"
    );
}

/// The row stays under the cursor when what its session does changes, and moves once it left.
#[test]
fn a_row_moves_only_once_the_cursor_left_it() {
    let mut a = page(vec![done("the-one", 5), done("two", 9), busy("three")]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let [Action::AssistantSay { id, .. }] = held_out(&mut a)[..] else {
        panic!("not sent");
    };
    a.assistant_sent(id, Instant::now());
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut().find(|s| s.info.name == "the-one");
    s.unwrap().info = busy("the-one").info;
    a.set_snapshot(snap);
    reread(&mut a, vec![ask(1, "one", "A?")]);
    assert!(at(&a, "the-one"));
    assert_eq!(under(&a, "Other sessions  2 ▾"), ["the-one", "two"]);
    later(&mut a, KeyCode::Down);
    assert!(at(&a, "two"));
    assert_eq!(under(&a, "Other sessions  1 ▾"), ["two"]);
    let working = line(&a, 120, 40, " Working  ");
    assert!(working.contains("Working  2"), "{working}");
    // Words that are not sent keep it too, wherever the cursor is.
    let mut a = page(vec![done("the-one", 5), done("two", 9)]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    press(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Down);
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut().find(|s| s.info.name == "the-one");
    s.unwrap().info = busy("the-one").info;
    a.set_snapshot(snap);
    reread(&mut a, vec![ask(1, "one", "A?")]);
    assert_eq!(under(&a, "Other sessions  2 ▾"), ["the-one", "two"]);
}

/// `u` from elsewhere comes back to the row, in the section it is in.
#[test]
fn u_from_another_row_comes_back_to_the_session() {
    let mut a = page(vec![done("the-one", 5), busy("two")]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let mut t = Instant::now() + Duration::from_secs(700);
    for key in [KeyCode::Home, KeyCode::Char('u')] {
        t += Duration::from_millis(400);
        key_at(&mut a, key, t);
    }
    assert!(at(&a, "the-one"), "{}", screen(&a, 120, 40));
    assert_eq!(a.assistant.reply_text(), "and the blog");
}

/// A machine that went offline: the words stay, on a row that says so.
#[test]
fn words_to_a_session_whose_machine_went_offline_stay_on_its_row() {
    let mut a = page(vec![done("the-one", 5), done("two", 9)]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    press(&mut a, KeyCode::Esc);
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut().find(|s| s.info.name == "the-one");
    s.unwrap().offline_since = Some(NOW);
    let m = snap.machines.iter_mut().find(|m| m.name == "laptop");
    m.unwrap().online = false;
    a.set_snapshot(snap);
    reread(&mut a, vec![ask(1, "one", "A?")]);
    let l = line(&a, 120, 40, "the-one");
    // The view runs on that machine, so only its agent can be away.
    assert!(l.contains("this machine's agent is not connected"), "{l}");
    assert_eq!(a.assistant.reply_text(), "and the blog");
}

/// With nothing to decide both lists are open.
#[test]
fn a_page_with_nothing_to_decide_shows_its_sessions() {
    let mut elsewhere = ask(1, "one", "A?");
    elsewhere["project"] = json!("acme/trip-planner");
    let mut a = open_app(
        vec![done("the-one", 5), busy("two")],
        vec![elsewhere],
        vec![],
    );
    for _ in 0..9 {
        if at(&a, "shop-app") {
            break;
        }
        press(&mut a, KeyCode::Down);
    }
    press(&mut a, KeyCode::Enter);
    assert!(a.assistant.on_page(), "{}", screen(&a, 120, 40));
    assert_eq!(under(&a, "Working  1 ▾"), ["two"]);
    assert_eq!(under(&a, "Other sessions  1 ▾"), ["the-one"]);
}

pub(super) const QUEUED: &str =
    "the reply is queued but the session did not restart (no such job); it is \
                      sent when the session next starts";

/// What the machine said of the words that were sent, as it comes in.
pub(super) fn answered(a: &mut App, sent: &[Action], error: &str) {
    use crate::fleet::view::{say_refused, Msg};
    let [Action::AssistantSay { id, text, .. }] = sent else {
        panic!("{sent:?}");
    };
    match say_refused(*id, text.clone(), "laptop", Some(error.to_owned())) {
        Msg::AssistantQueued { id } => a.assistant_queued(id, Instant::now()),
        Msg::AssistantRestore {
            id,
            text,
            reason,
            unconfirmed,
        } => a.assistant_restore(id, text, reason, unconfirmed, Instant::now()),
        _ => panic!("no word of it"),
    }
}

/// A machine that has the words and could not wake the session: it sends them when that starts, so
/// no key here sends them a second time.
#[test]
fn queued_words_are_never_sent_twice() {
    let mut a = page(vec![
        over("the-one", SessionState::Stopped, 5, ""),
        done("two", 9),
    ]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    answered(&mut a, &sent, QUEUED);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains("queued on laptop · goes when it"), "{text}");
        assert!(text.contains("and the blog"), "{text}");
        assert!(
            !text.contains("not sent") && !text.contains("You say"),
            "{text}"
        );
    }
    let quit = a.assistant_unsent().join(" ");
    assert!(quit.contains("queued on laptop"), "{quit}");
    let nothing_goes = |a: &mut App| {
        reread(a, vec![ask(1, "one", "A?")]);
        for key in [
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::Enter,
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Enter,
            KeyCode::Char(' '),
            KeyCode::Enter,
            KeyCode::Char('u'),
        ] {
            let act = later(a, key);
            assert_eq!(act, Action::None, "{key:?}");
        }
        // Nor does the view ask the server what became of an item that is its own.
        assert_eq!(a.assistant_flush(Instant::now()), []);
        assert_eq!(a.assistant.reply_text(), "");
    };
    nothing_goes(&mut a);
    // More words are more words.
    say_here(&mut a, "one more");
    later(&mut a, KeyCode::Char('!'));
    later(&mut a, KeyCode::Enter);
    let more = held_out(&mut a);
    assert!(matches!(&more[..], [Action::AssistantSay { text, .. }] if text == "one more!"));
    answered(&mut a, &more, QUEUED);
    // It runs: the machine has sent them, and the row is the session's again.
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut().find(|s| s.info.name == "the-one");
    s.unwrap().info = busy("the-one").info;
    a.set_snapshot(snap);
    a.assistant_tick(Instant::now());
    nothing_goes(&mut a);
    let text = screen(&a, 120, 60);
    assert!(
        !text.contains("queued") && !text.contains("and the blog"),
        "{text}"
    );
    assert_eq!(a.assistant_unsent(), Vec::<String>::new());
}

/// The view with `f` done to the session `name` in a new snapshot.
fn changed(a: &mut App, name: &str, f: impl Fn(&mut FleetSession)) {
    let mut snap = a.snap.clone();
    let s = snap.sessions.iter_mut().find(|s| s.info.name == name);
    f(s.unwrap());
    a.set_snapshot(snap);
    a.assistant_tick(Instant::now());
}

/// A page with words queued for `the-one`.
fn queued() -> App {
    let mut a = page(vec![
        over("the-one", SessionState::Stopped, 5, ""),
        done("two", 9),
    ]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    answered(&mut a, &sent, QUEUED);
    a
}

/// A session that ran when its words were queued has them only once it starts again.
#[test]
fn a_note_goes_when_its_session_starts_after_it() {
    let mut a = page(vec![busy("the-one"), done("two", 9)]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    answered(&mut a, &sent, QUEUED);
    let shows = |a: &App| line(a, 120, 40, "the-one").contains("queued on laptop");
    let stop = |s: &mut FleetSession| s.info = over("the-one", SessionState::Stopped, 5, "").info;
    let run = |s: &mut FleetSession| s.info = busy("the-one").info;
    assert!(shows(&a));
    changed(&mut a, "the-one", run);
    assert!(shows(&a), "it runs still");
    changed(&mut a, "the-one", stop);
    assert!(shows(&a));
    changed(&mut a, "the-one", run);
    assert!(!shows(&a));
    assert_eq!(a.assistant_unsent(), Vec::<String>::new());
}

/// Words queued for a session that is missing from the list: it did not run then, so once it is seen
/// to run on the machine it was last listed on they went. On another one they did not.
#[test]
fn words_queued_for_a_missing_session_go_with_its_start() {
    for (on, went) in [("laptop", true), ("mini-2", false)] {
        let mut one = over("one", SessionState::Stopped, 5, "");
        one.info.session_id = three(1)["session_id"].as_str().unwrap().into();
        let mut back = busy("one");
        back.info.session_id.clone_from(&one.info.session_id);
        back.machine = on.into();
        let mut a = paged(open_app(vec![one, done("two", 9)], vec![three(1)], vec![]));
        let mut snap = a.snap.clone();
        snap.sessions.retain(|s| s.info.name != "one");
        a.set_snapshot(snap.clone());
        say_here(&mut a, "red");
        later(&mut a, KeyCode::Enter);
        assert_eq!(held_out(&mut a).len(), 1);
        a.assistant_queued(1, Instant::now());
        assert_eq!(a.assistant.notes_all().len(), 1);
        snap.sessions.push(back);
        a.set_snapshot(snap);
        let notes = a.assistant.notes_all();
        assert_eq!(notes.is_empty(), went, "{notes:?}");
        assert!(went || notes[0].4, "{notes:?}");
    }
}

/// A session that is only missing from the list may still have its words: they can't be taken up, and
/// `x` takes them off the page alone.
#[test]
fn a_note_of_a_session_that_is_not_listed_stays_queued() {
    let mut a = queued();
    put(&mut a, None);
    go(&mut a, "the-one");
    let says = "queued on laptop, which doesn't list the session now";
    assert!(
        screen(&a, 120, 40).contains(says),
        "{}",
        screen(&a, 120, 40)
    );
    assert!(!a.assistant_footer(120).contains("take them up"));
    later(&mut a, KeyCode::Char(' '));
    assert_eq!(a.assistant.reply_text(), "");
    later(&mut a, KeyCode::Esc);
    later(&mut a, KeyCode::Char('x'));
    assert_eq!(footer(&a), "hidden here; laptop may still send it");
    assert!(!screen(&a, 120, 40).contains(says));
    assert!(a.assistant_unsent().join(" ").contains("and the blog"));
    // Seen on another machine they don't go any more: that is said again.
    put(&mut a, Some("mini-2"));
    let text = screen(&a, 120, 40);
    assert!(text.contains("but the session moved: not sent"), "{text}");
}

/// Its session moved: the words don't go any more, also when it comes back, and are the owner's to
/// take up or to clear.
#[test]
fn queued_words_of_a_session_that_moved_are_the_owners_again() {
    let lost = || {
        let mut a = queued();
        put(&mut a, Some("mini-2"));
        put(&mut a, Some("laptop"));
        // It runs there again, without them.
        changed(&mut a, "the-one", |s| s.info = busy("the-one").info);
        go(&mut a, "the-one");
        a
    };
    let says = "queued on laptop, but the session moved: not sent";
    let a = lost();
    for (w, h) in [(120, 40), (80, 24)] {
        let whole = screen(&a, w, h);
        assert!(whole.contains("and the blog"), "{whole}");
        let foot = a.assistant_footer(w.into());
        assert!(foot.contains("space take them up again"), "{foot}");
        assert!(foot.contains("x clear the queued words"), "{foot}");
    }
    assert!(
        screen(&a, 120, 40).contains(says),
        "{}",
        screen(&a, 120, 40)
    );
    let quit = a.assistant_unsent().join(" ");
    assert!(
        quit.contains("not sent to the-one: \"and the blog\""),
        "{quit}"
    );
    // Taken up they are a draft like any other, once.
    let mut a = lost();
    later(&mut a, KeyCode::Char(' '));
    assert!(a.assistant.writing());
    assert_eq!(a.assistant.reply_text(), "and the blog");
    assert!(!screen(&a, 120, 40).contains("queued on"));
    later(&mut a, KeyCode::Enter);
    assert_eq!(said(&held_out(&mut a)).1, "and the blog");
    assert_eq!(a.assistant.notes_all(), []);
    // Before what is written there already.
    let mut a = queued();
    say_here(&mut a, "draft");
    press(&mut a, KeyCode::Esc);
    put(&mut a, Some("mini-2"));
    later(&mut a, KeyCode::Char(' '));
    assert_eq!(a.assistant.reply_text(), "and the blog\ndraft");
    // `x` clears them, and says them once more; `esc` does what it does anywhere.
    let mut a = lost();
    assert_eq!(later(&mut a, KeyCode::Char('x')), Action::None);
    assert!(a.assistant.on_page());
    assert_eq!(footer(&a), "cleared: \"and the blog\"");
    assert!(!screen(&a, 120, 40).contains("queued on"));
    assert_eq!(a.assistant.every_word().trim(), "");
    let mut a = lost();
    later(&mut a, KeyCode::Esc);
    assert!(!a.assistant.on_page());
    assert!(a.assistant.every_word().contains("and the blog"));
}

/// Words that don't go need the owner: no screen says that nothing does.
#[test]
fn a_lost_note_is_counted() {
    let mut a = queued();
    put(&mut a, Some("mini-2"));
    reread(&mut a, vec![]);
    let nothing = |text: &str| {
        for t in [
            "othing needs you",
            "needs you.",
            "nothing open",
            "nothing left",
        ] {
            assert!(!text.contains(t), "{t}: {text}");
        }
    };
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        nothing(&text);
        assert!(text.contains("1 not sent"), "{text}");
    }
    press(&mut a, KeyCode::Esc);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        nothing(&text);
        assert!(text.contains("1 not sent"), "{text}");
    }
}

/// A decision whose answer was queued and doesn't go is to be made again, with the words there.
#[test]
fn a_decision_with_a_lost_answer_is_open() {
    let sid = ask(1, "one", "A?")["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let on = |machine: &str| {
        let mut s = over("one", SessionState::Stopped, 5, "");
        s.info.session_id = sid.clone();
        s.machine = machine.into();
        s
    };
    let mut a = paged(open_app(
        vec![on("laptop"), done("two", 9)],
        vec![ask(1, "one", "A?")],
        vec![],
    ));
    say_here(&mut a, "the short one");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    a.assistant_queued(1, Instant::now());
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("nothing left") && text.contains("1 answered"),
        "{text}"
    );
    // Further words are no answer to it.
    say_here(&mut a, "and soon");
    later(&mut a, KeyCode::Enter);
    let more = held_out(&mut a);
    assert!(
        matches!(&more[..], [Action::AssistantSay { id: 1, text, .. }] if text == "and soon"),
        "{more:?}"
    );
    a.assistant_queued(1, Instant::now());
    let mut snap = a.snap.clone();
    snap.sessions.retain(|s| s.info.session_id != sid);
    snap.sessions.push(on("mini-2"));
    a.set_snapshot(snap);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(
            text.contains("1 decision") && !text.contains("nothing left"),
            "{text}"
        );
        assert!(
            text.contains("the short one") && text.contains("and soon"),
            "{text}"
        );
        assert!(text.contains("2 not sent"), "{text}");
    }
    later(&mut a, KeyCode::Char(' '));
    assert_eq!(a.assistant.reply_text(), "the short one\nand soon");
    later(&mut a, KeyCode::Enter);
    let again = held_out(&mut a);
    assert!(
        matches!(&again[..], [Action::AssistantAnswer { id: 1, .. }]),
        "{again:?}"
    );
}

/// The same with the item as the server has it once the words were queued: answered, and handled.
#[test]
fn a_lost_answer_shows_though_the_server_has_it_as_answered() {
    use super::super::super::super::{answer_failed, Msg};
    let sid = ask(1, "one", "A?")["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let on = |machine: &str| {
        let mut s = over("one", SessionState::Stopped, 5, "");
        s.info.session_id = sid.clone();
        s.machine = machine.into();
        s
    };
    let all = vec![on("laptop"), done("two", 9)];
    let mut a = paged(open_app(all, vec![ask(1, "one", "A?")], vec![]));
    say_here(&mut a, "the short one");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    // As the server says it.
    let refused = crate::fleet::retry::Refused {
        status: reqwest::StatusCode::BAD_GATEWAY,
        retry_after: None,
        message: "the reply is queued but the session did not restart; it is sent when the \
                  session next starts"
            .into(),
        code: Some("queued".into()),
    };
    let msg = answer_failed(1, "the short one".into(), false, &refused.into());
    assert!(matches!(msg, Msg::AssistantQueued { id: 1 }));
    a.assistant_queued(1, Instant::now());
    let mut answered = ask(1, "one", "A?");
    answered["resolution"] = json!("answered");
    answered["queued"] = json!(true);
    let again = |a: &mut App| {
        load(a, overview(vec![], vec![], vec![answered.clone()]), vec![]);
    };
    again(&mut a);
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains("queued on laptop"), "{text}");
        assert!(!text.contains("not sent"), "{text}");
    }
    let mut snap = a.snap.clone();
    snap.sessions.retain(|s| s.info.session_id != sid);
    snap.sessions.push(on("mini-2"));
    a.set_snapshot(snap);
    again(&mut a);
    // Also on a page that is opened only now.
    for reopened in [false, true] {
        if reopened {
            press(&mut a, KeyCode::Esc);
            let text = screen(&a, 120, 40);
            assert!(text.contains("1 not sent"), "{text}");
            assert!(!text.contains("othing needs you"), "{text}");
            press(&mut a, KeyCode::Enter);
        }
        for (w, h) in [(120, 40), (80, 24)] {
            let text = screen(&a, w, h);
            assert!(text.contains("the short"), "{text}");
            assert!(!text.contains("without you"), "{text}");
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(line.contains("the session moved: not sent"), "{text}");
            assert!(text.contains("1 not sent"), "{text}");
            assert!(!text.contains("nothing left"), "{text}");
        }
    }
    // The cursor is on it.
    later(&mut a, KeyCode::Char(' '));
    assert_eq!(a.assistant.reply_text(), "the short one");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    // The server takes no second answer to it: they go to its session.
    assert!(
        matches!(&sent[..], [Action::AssistantSay { id: 1, session_id, text }]
            if *session_id == sid && text == "the short one"),
        "{sent:?}"
    );
}

/// Another dialog is open: the server refused the words. They are a draft again with why, and going
/// past that says what would get them.
#[test]
fn a_refusal_for_another_dialog_says_where_the_words_would_go() {
    use super::super::super::super::{answer_failed, Msg};
    let mut a = page(vec![done("two", 9)]);
    say_here(&mut a, "yes");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    let refused = crate::fleet::retry::Refused {
        status: reqwest::StatusCode::CONFLICT,
        retry_after: None,
        message: "the session has moved on: send with \"force\": true to answer anyway".into(),
        code: Some("moved_on".into()),
    };
    let Msg::AssistantConflict { id, text, reason } =
        answer_failed(1, "yes".into(), false, &refused.into())
    else {
        panic!("a refusal that is asked about")
    };
    a.assistant_conflict(id, text, reason, Instant::now());
    let sid = ask(1, "one", "A?")["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut snap = a.snap.clone();
    snap.sessions.retain(|s| s.info.session_id != sid);
    let mut one = asks("one", "answer: Drop the database? (Yes / No)");
    one.info.session_id = sid;
    snap.sessions.push(one);
    a.set_snapshot(snap);
    press(&mut a, KeyCode::Home);
    assert!(screen(&a, 120, 40).contains("not sent: one has moved on"));
    later(&mut a, KeyCode::Tab);
    assert_eq!(a.assistant.reply_text(), "yes");
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.confirming());
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            line.contains(
                "y answers \"Drop the database? (Yes / No)\" with \"yes\" · drops data · can't be \
                 undone: drops a database one has moved on. Send anyway? y send · n cancel"
            ),
            "{text}"
        );
    }
    // `n` sends nothing, and the words stay.
    later(&mut a, KeyCode::Char('n'));
    assert_eq!(held_out(&mut a), []);
    assert_eq!(a.assistant.reply_text(), "yes");
}

/// What `y` does is said of the question that is open now: what the answer did for its own is said
/// only where that is still the one.
#[test]
fn sending_anyway_says_what_gets_the_words() {
    let merge = "Merge PR #12 now?";
    let own = format!("answer: {merge} (Merge it / Not yet)");
    let sends = "y sends \"Merge it\" to whatever it asks now one has";
    for (question, topic, reply, open, says) in [
        (
            merge,
            "Cart",
            "Merge it",
            Some(own.as_str()),
            "y merges #12 It asks now: \"Merge PR",
        ),
        (merge, "Cart", "Merge it", None, sends),
        (
            merge,
            "Cart",
            "Merge it",
            Some("answer: Which colour? (Red / Blue)"),
            "y answers \"Which colour? (Red / Blue)\" with \"Merge it\" one has",
        ),
        (
            merge,
            "Cart",
            "Merge it",
            Some("answer: Shall I drop the old table?"),
            "y answers \"Shall I drop the old table?\" with \"Merge it\" · its question mentions a drop one has",
        ),
        (
            merge,
            "Cart",
            "Yes",
            Some("answer: Shall I delete the old table?"),
            "y answers \"Shall I delete the old table?\" with \"Yes\" · can't be undone: deletes",
        ),
        (
            merge,
            "Cart",
            "Yes",
            Some("approve Bash: rm -rf build"),
            "y answers \"approve Bash: rm -rf build\" with \"Yes\" · its question mentions",
        ),
        // The same words may be another question's: what they are about is not in them.
        (
            "Continue?",
            "Merge PR #12",
            "Yes",
            Some("answer: Continue?"),
            "y answers \"Continue?\" with \"Yes\" one has",
        ),
    ] {
        let mut v = ask(1, "one", question);
        v["suggested_answers"] = json!([reply, "Not yet"]);
        v["brief"] = json!({"topic": topic, "needs": "Say whether.", "recommend_action": "none"});
        let mut a = paged(open_app(vec![done("two", 9)], vec![v.clone()], vec![]));
        later(&mut a, KeyCode::Char('1'));
        later(&mut a, KeyCode::Enter);
        assert_eq!(held_out(&mut a).len(), 1);
        let why = "the session has moved on".to_owned();
        a.assistant_conflict(1, reply.into(), why, Instant::now());
        let sid = v["session_id"].as_str().unwrap();
        let mut snap = a.snap.clone();
        snap.sessions.retain(|s| s.info.session_id != sid);
        let mut one = open.map_or_else(|| done("one", 1), |q| asks("one", q));
        one.info.session_id = sid.into();
        snap.sessions.push(one);
        a.set_snapshot(snap);
        press(&mut a, KeyCode::Home);
        later(&mut a, KeyCode::Tab);
        later(&mut a, KeyCode::Enter);
        assert!(a.assistant.confirming());
        for (w, h) in [(120, 40), (80, 24)] {
            let text = screen(&a, w, h);
            let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(line.contains(says), "{says}: {text}");
            assert_eq!(
                line.contains("y merges"),
                says.contains("y merges"),
                "{text}"
            );
        }
        // And so do its held row and the footer, for as long as it can be taken back.
        later(&mut a, KeyCode::Char('y'));
        let own = says.contains("y merges");
        for (w, h) in [(120, 40), (80, 24), (60, 24)] {
            let lines = lines_of(&a, w, h);
            let row = lines
                .iter()
                .find(|l| l.contains("s · u ") && l.contains(topic));
            let row = row.unwrap_or_else(|| panic!("{w}: {lines:#?}"));
            let foot = foot_of(&lines);
            for l in [row, &foot] {
                assert_eq!(l.contains("merges #12"), own, "{w}: {l}");
            }
            let goes = match open {
                _ if own => "merges #12",
                None => "goes to whatever it asks now",
                Some(_) => "answers \"",
            };
            assert!(w < 80 || row.contains(goes), "{w}: {row}");
            let deletes = says.contains("can't be undone");
            assert!(!deletes || row.contains("deletes"), "{w}: {row}");
        }
        // Taken back, they are for their own question again.
        later(&mut a, KeyCode::Char('u'));
        assert!(!screen(&a, 120, 40).contains("answers \""));
    }
}

/// One that no judge has read has its question and takes an answer.
#[test]
fn an_unread_item_shows_and_takes_an_answer() {
    let mut v = ask(1, "one", "Which kettle leads?");
    v["reason"] = json!("couldn't judge: daily run cap reached");
    v["unread"] = json!({"why": "limit", "next_at": NOW + 1000, "final": false});
    v["asked_at"] = json!(NOW - 1000);
    v["looks"] = json!([{"label": "The mock", "target": "https://example.com/mock"}]);
    v["asked"] = json!({"at": NOW - 1000, "short": true});
    let mut a = paged(open_app(vec![done("two", 9)], vec![v], vec![]));
    for (w, h) in [(120, 40), (80, 24)] {
        let text = screen(&a, w, h);
        assert!(text.contains("Which kettle leads?"), "{text}");
        assert!(text.contains("1 decision"), "{text}");
    }
    say_here(&mut a, "the red one");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    assert!(
        matches!(&sent[..], [Action::AssistantAnswer { id: 1, text, force: false }]
            if text == "the red one"),
        "{sent:?}"
    );
}

/// Only what was sent is queued: words that are held again since are not.
#[test]
fn only_words_on_their_way_become_a_note() {
    let mut a = page(vec![over("the-one", SessionState::Stopped, 5, "")]);
    go(&mut a, "the-one");
    say_here(&mut a, "first");
    later(&mut a, KeyCode::Enter);
    let (id, _) = said(&held_out(&mut a));
    a.assistant_sent(id, Instant::now());
    say_here(&mut a, "second");
    later(&mut a, KeyCode::Enter);
    a.assistant_queued(id, Instant::now());
    assert_eq!(a.assistant.notes_all(), []);
    assert_eq!(a.assistant.held_text().unwrap().1, "second");
}

/// `the-one` is on machine `on` now, stopped; with none it left the fleet.
fn put(a: &mut App, on: Option<&str>) {
    let mut snap = a.snap.clone();
    snap.sessions.retain(|s| s.info.name != "the-one");
    if let Some(on) = on {
        let mut s = over("the-one", SessionState::Stopped, 5, "");
        s.machine = on.into();
        snap.sessions.push(s);
    }
    a.set_snapshot(snap);
    a.assistant_tick(Instant::now());
}

/// The one thing that was sent, as what the machine answers it with.
fn said(sent: &[Action]) -> (i64, String) {
    match sent {
        [Action::AssistantSay { id, text, .. }] => (*id, text.clone()),
        _ => panic!("{sent:?}"),
    }
}

/// A note is no part of what is written after it, which is sent by itself.
#[test]
fn a_draft_beside_a_note_that_is_lost_goes_as_it_is() {
    let mut a = queued();
    say_here(&mut a, "draft");
    put(&mut a, Some("mini-2"));
    let text = screen(&a, 120, 40);
    assert!(text.contains("You say    draft"), "{text}");
    later(&mut a, KeyCode::Enter);
    assert_eq!(a.assistant.held_text().unwrap().1, "draft");
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("you said \"draft\" · sends in") && text.contains("and the blog"),
        "{text}"
    );
    // Held words are taken back first.
    assert!(!footer(&a).contains("space take them up"), "{}", footer(&a));
    assert_eq!(said(&held_out(&mut a)).1, "draft");
    assert!(screen(&a, 120, 40).contains("and the blog"));
}

/// What becomes of words after them is nothing to a note.
#[test]
fn words_that_come_back_leave_the_note() {
    for unconfirmed in [false, true] {
        let mut a = queued();
        say_here(&mut a, "one more");
        later(&mut a, KeyCode::Enter);
        let (id, text) = said(&held_out(&mut a));
        a.assistant_restore(id, text, "no server".into(), unconfirmed, Instant::now());
        let text = screen(&a, 120, 40);
        assert!(
            text.contains("and the blog") && text.contains("one more"),
            "{text}"
        );
        assert!(text.contains("queued on laptop"), "{text}");
        let quit = a.assistant_unsent().join("\n");
        assert!(
            quit.contains("and the blog") && quit.contains("one more"),
            "{quit}"
        );
    }
}

/// Each note says the machine that has it, whatever its session did meanwhile.
#[test]
fn each_note_has_its_own_machine() {
    let mut a = queued();
    say_here(&mut a, "one more");
    later(&mut a, KeyCode::Enter);
    put(&mut a, Some("mini-2"));
    let more = held_out(&mut a);
    answered(&mut a, &more, QUEUED);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("queued on laptop, but the session moved: not sent"),
        "{text}"
    );
    assert!(
        text.contains("\"one more\" · queued on mini-2 · goes when"),
        "{text}"
    );
    assert!(text.contains("and the blog"), "{text}");
    // Back on the first machine neither goes.
    put(&mut a, Some("laptop"));
    let text = screen(&a, 120, 40);
    for on in ["laptop", "mini-2"] {
        let says = format!("queued on {on}, but the session moved: not sent");
        assert!(text.contains(&says), "{text}");
    }
}

/// The shop's page with decision 1 of the session `one`, which asks the first `n` of three things.
fn three(n: usize) -> Value {
    let mut v = several(1, "one");
    let mut all = json!([
        {"label": "Colour", "ask": "Which colour?", "options": ["Red", "Blue"]},
        {"label": "Size", "ask": "Which size?", "options": ["Small", "Large"]},
        {"label": "Name", "ask": "What is it called?", "options": ["Cart", "Basket"]}
    ]);
    all.as_array_mut().unwrap().truncate(n);
    v["brief"]["parts"] = all;
    v
}

/// The words kept of a question that went are no note's, and taking one up leaves them.
#[test]
fn kept_words_outlive_a_note() {
    let mut one = over("one", SessionState::Stopped, 5, "");
    one.info.session_id = three(3)["session_id"].as_str().unwrap().into();
    let mut a = paged(open_app(vec![one, done("two", 9)], vec![three(3)], vec![]));
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    say_here(&mut a, "trolley");
    press(&mut a, KeyCode::Esc);
    reread(&mut a, vec![three(2)]);
    let mut t = Instant::now() + Duration::from_secs(900);
    key_at(&mut a, KeyCode::Enter, t);
    t += Duration::from_secs(6);
    assert_eq!(a.assistant_tick(t).len(), 1);
    a.assistant_queued(1, t);
    assert!(a.assistant.every_word().contains("trolley"));
    let mut snap = a.snap.clone();
    for s in snap.sessions.iter_mut().filter(|s| s.info.name == "one") {
        s.machine = "mini-2".into();
    }
    a.set_snapshot(snap);
    press(&mut a, KeyCode::Home);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("queued on laptop, but the session moved: not sent"),
        "{text}"
    );
    t += Duration::from_secs(1);
    key_at(&mut a, KeyCode::Char(' '), t);
    assert!(a.assistant.reply_text().contains("Colour: red."));
    let text = screen(&a, 120, 40);
    assert!(text.contains("trolley"), "{text}");
    let quit = a.assistant_unsent().join("\n");
    assert!(
        quit.contains("trolley") && quit.contains("Colour: red."),
        "{quit}"
    );
}

/// Its decision closed with a draft at several questions: the words go before all of that.
#[test]
fn a_lost_note_goes_before_a_draft_of_several_answers() {
    let mut one = over("one", SessionState::Stopped, 5, "");
    one.info.session_id = three(2)["session_id"].as_str().unwrap().into();
    let mut a = paged(open_app(vec![one, done("two", 9)], vec![three(2)], vec![]));
    let answer = |a: &mut App, words: [&str; 2]| {
        for w in words {
            say_here(a, w);
            later(a, KeyCode::Enter);
        }
    };
    answer(&mut a, ["navy", "huge"]);
    // They came back as a draft, and what was written instead is queued.
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char('u'));
    let draft = a.assistant.reply_text();
    assert_eq!(draft, "Colour: navy\nSize: huge");
    a.assistant.lose_note(1, "crimson");
    reread(&mut a, vec![ask(2, "other", "B?")]);
    press(&mut a, KeyCode::Home);
    later(&mut a, KeyCode::Char(' '));
    assert_eq!(a.assistant.notes_all(), []);
    let words = a.assistant.reply_text();
    assert_eq!(words, format!("crimson\n{draft}"));
    let quit = a.assistant_unsent().join("\n");
    assert_eq!(quit.matches("navy").count(), 1, "{quit}");
}

/// An answer that came back, taken up, changed and held again is there once after `u`.
#[test]
fn undone_words_that_came_back_before_are_there_once() {
    let mut a = page(vec![done("two", 9)]);
    say_here(&mut a, "the short one");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    let t = Instant::now();
    a.assistant_restore(1, "the short one".into(), "no server".into(), false, t);
    later(&mut a, KeyCode::Tab);
    say_here(&mut a, " please");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Char('u'));
    assert_eq!(a.assistant.reply_text(), "the short one please");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    a.assistant_sent(1, t);
    assert_eq!(a.assistant_unsent(), Vec::<String>::new());
}

/// Words that came back and were taken up are kept when their question goes: they are not taken up
/// a second time beside that.
#[test]
fn words_that_came_back_are_taken_up_once() {
    let mut a = paged(open_app(vec![done("two", 9)], vec![three(3)], vec![]));
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    say_here(&mut a, "trolley");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    let t = Instant::now();
    let text = String::from("Colour: red.\nSize: small.\nName: trolley");
    a.assistant_restore(1, text.clone(), "no server".into(), false, t);
    later(&mut a, KeyCode::Tab);
    assert_eq!(a.assistant.reply_text(), text);
    reread(&mut a, vec![three(1)]);
    later(&mut a, KeyCode::Tab);
    let quit = a.assistant_unsent().join("\n");
    assert_eq!(quit.matches("trolley").count(), 1, "{quit}");
    // Asked again, it is at its question as it was, once.
    reread(&mut a, vec![three(3)]);
    let reply = a.assistant.reply_text();
    assert_eq!(reply.matches("trolley").count(), 1, "{reply}");
    let quit = a.assistant_unsent().join("\n");
    assert_eq!(quit.matches("trolley").count(), 1, "{quit}");
}

/// The same when the decision is taken off the list: what is kept of them is there once.
#[test]
fn words_taken_up_are_there_once_off_the_list() {
    let mut a = paged(open_app(vec![done("two", 9)], vec![three(3)], vec![]));
    later(&mut a, KeyCode::Char('1'));
    later(&mut a, KeyCode::Char('1'));
    say_here(&mut a, "trolley");
    later(&mut a, KeyCode::Enter);
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    let text = String::from("Colour: red.\nSize: small.\nName: trolley");
    a.assistant_restore(1, text, "no server".into(), false, Instant::now());
    later(&mut a, KeyCode::Tab);
    reread(&mut a, vec![three(1)]);
    later(&mut a, KeyCode::Tab);
    assert_eq!(a.assistant.reply_text(), "", "its question is gone");
    a.assistant.let_go(1);
    assert_eq!(a.assistant.returned_count(), 0);
    let words = a.assistant.every_word();
    assert_eq!(words.matches("trolley").count(), 1, "{words}");
}

/// A session as its machines have it, which the view only learns of from a snapshot.
struct World {
    name: &'static str,
    id: String,
    on: &'static str,
    runs: bool,
    listed: bool,
    /// What waits on its machine for it to start.
    queue: Vec<String>,
}

/// Queueing, refusals, deliveries, starts, moves, questions that go and keys, in any order, with two
/// machines that each have their own queue and a move that leaves none behind. Every word the owner
/// typed is in a draft, held, in a note, delivered or cleared by them; none is delivered twice; and
/// the lines at the end have all that did not arrive.
fn no_word_is_lost_or_goes_twice_in_any_order(seeds: std::ops::RangeInclusive<u64>) {
    fn next(s: &mut u64) -> usize {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 8) as usize
    }
    fn words(text: &str) -> Vec<String> {
        let all = text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
        all.filter(|w| w.ends_with('_'))
            .map(str::to_owned)
            .collect()
    }
    let sid = three(3)["session_id"].as_str().unwrap().to_owned();
    let (mut queues, mut taken, mut clears, mut starts, mut hides) = (0, 0, 0, 0, 0);
    for seed in seeds {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut world =
            [("one", sid.clone()), ("the-one", "s-the-one".to_owned())].map(|(name, id)| World {
                name,
                id,
                on: "laptop",
                runs: false,
                listed: true,
                queue: Vec::new(),
            });
        let look = |world: &[World]| -> Vec<FleetSession> {
            let listed = world.iter().filter(|w| w.listed);
            let all = listed.map(|w| {
                let mut x = match w.runs {
                    true => busy(w.name),
                    false => over(w.name, SessionState::Stopped, 5, ""),
                };
                x.info.session_id.clone_from(&w.id);
                x.machine = w.on.into();
                x
            });
            all.collect()
        };
        let mut a = paged(open_app(look(&world), vec![three(3)], vec![]));
        let mut t = Instant::now() + Duration::from_secs(1000);
        let mut typed: Vec<String> = Vec::new();
        let (mut gone, mut cleared): (Vec<String>, Vec<String>) = Default::default();
        // What is on its way: the item, its words, the session, and where that was then.
        let mut out: Vec<(i64, String, usize, &str)> = Vec::new();
        let mut log: Vec<String> = Vec::new();
        for _ in 0..90 {
            t += Duration::from_millis([200, 700, 2500, 6000][next(&mut s) % 4]);
            let before = a.assistant.notes_all();
            let mut key = None;
            match next(&mut s) % 22 {
                0..=3 => key = Some(KeyCode::Enter),
                4 => key = Some(KeyCode::Down),
                5 => key = Some(KeyCode::Up),
                6 => key = Some(KeyCode::Char('u')),
                7 | 21 => key = Some(KeyCode::Char('x')),
                8 => key = Some(KeyCode::Esc),
                9 => key = Some(KeyCode::Char('1')),
                10 => key = Some(KeyCode::Tab),
                11..=13 => {
                    if !a.assistant.writing() {
                        key_at(&mut a, KeyCode::Char(' '), t);
                    }
                    if a.assistant.writing() {
                        // Not into the middle of a word.
                        key_at(&mut a, KeyCode::End, t);
                        let w = format!("w{}_", typed.len());
                        a.paste(&format!(" {w} "), t);
                        log.push(format!("type {w}"));
                        typed.push(w);
                    }
                }
                14..=16 if !out.is_empty() => {
                    let (id, text, n, on) = out.remove(0);
                    let how = next(&mut s) % 6;
                    log.push(format!("{how} for {id} {text:?}"));
                    match how {
                        0 => a.assistant_restore(id, text, "no server".into(), false, t),
                        1 => a.assistant_restore(id, text, "no answer".into(), true, t),
                        2 => {
                            gone.extend(words(&text));
                            a.assistant_sent(id, t);
                        }
                        _ => {
                            queues += 1;
                            // Nothing is queued for one that runs. The view may not know that one
                            // it lists has stopped; one it doesn't list has to start for it.
                            world[n].runs &= world[n].listed;
                            // A move since took the queue there with it.
                            if world[n].on == on {
                                world[n].queue.push(text);
                            }
                            a.assistant_queued(id, t);
                        }
                    }
                }
                17..=19 => {
                    let w = &mut world[next(&mut s) % 2];
                    match next(&mut s) % 6 {
                        0 | 1 => {
                            w.listed = true;
                            if !w.runs {
                                starts += w.queue.len();
                                gone.extend(w.queue.drain(..).flat_map(|t| words(&t)));
                            }
                            w.runs = true;
                        }
                        2 => w.runs = false,
                        3 => w.listed = !w.listed,
                        _ if w.listed => {
                            w.on = if w.on == "laptop" { "mini-2" } else { "laptop" };
                            w.queue.clear();
                        }
                        _ => {}
                    }
                    log.push(format!("{} on {} {} {}", w.name, w.on, w.runs, w.listed));
                    let mut snap = a.snap.clone();
                    snap.sessions = look(&world);
                    a.set_snapshot(snap);
                }
                _ => {
                    let n = next(&mut s) % 4;
                    log.push(format!("asks {n}"));
                    let mut all = vec![ask(2, "other", "B?")];
                    if n > 0 {
                        all.insert(0, three(n));
                    }
                    reread(&mut a, all);
                }
            }
            if let Some(key) = key {
                log.push(format!("{key:?}"));
                if matches!(key, KeyCode::Char(_)) && a.assistant.writing() {
                    key_at(&mut a, KeyCode::End, t);
                }
                key_at(&mut a, key, t);
                if !a.assistant.on_page() {
                    key_at(&mut a, KeyCode::Enter, t);
                }
            }
            for act in a.assistant_tick(t) {
                let (id, text) = match act {
                    Action::AssistantSay { id, text, .. }
                    | Action::AssistantAnswer { id, text, .. } => (id, text),
                    _ => continue,
                };
                // Decision 2 is of a session nobody has: as good as that of the other one.
                let n = usize::from(id < 0 && a.assistant.session_of_say(id) == "s-the-one");
                out.push((id, text, n, world[n].on));
            }
            let after = a.assistant.notes_all();
            let all = words(&a.assistant.every_word());
            for (_, _, _, text, was_lost) in
                (before.iter()).filter(|n| !after.iter().any(|o| o.0 == n.0))
            {
                for w in words(text) {
                    if gone.contains(&w) {
                        continue;
                    }
                    assert!(was_lost, "{seed}: {w} of a queued note {log:#?}");
                    if all.contains(&w) {
                        taken += 1;
                    } else {
                        assert_eq!(key, Some(KeyCode::Char('x')), "{seed}: {w} {log:#?}");
                        clears += 1;
                        cleared.push(w);
                    }
                }
            }
            let said = a.status.as_ref().map_or("", |s| s.text.as_str());
            hides += usize::from(said.starts_with("hidden here"));
            let quit = words(&a.assistant_unsent().join("\n"));
            for w in &typed {
                let went = gone.iter().filter(|g| *g == w).count();
                assert!(went <= 1, "{seed}: {w} went {went} times {log:#?}");
                if went == 0 && !cleared.contains(w) {
                    assert!(all.contains(w), "{seed}: {w} {log:#?}");
                    assert!(quit.contains(w), "{seed}: {w} at the end {log:#?}");
                }
            }
        }
    }
    let all = [queues, taken, clears, starts, hides];
    assert!(all.iter().all(|n| *n > 0), "{all:?}");
}

in_parts!(no_word_is_lost_or_goes_twice_in_any_order:
    from_1(1..=60), from_61(61..=120), from_121(121..=180), from_181(181..=240),
    from_241(241..=299),
);

/// A decision whose answer is queued has its row again when its page is opened again.
#[test]
fn a_queued_decision_is_on_its_page_again() {
    let mut a = page(vec![done("two", 9)]);
    later(&mut a, KeyCode::Char(' '));
    type_text(&mut a, "the short one");
    later(&mut a, KeyCode::Enter);
    assert_eq!(held_out(&mut a).len(), 1);
    a.assistant_queued(1, Instant::now());
    reread(&mut a, vec![ask(2, "other", "B?")]);
    assert!(screen(&a, 120, 40).contains("queued on"));
    press(&mut a, KeyCode::Esc);
    assert!(!a.assistant.on_page());
    press(&mut a, KeyCode::Enter);
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("you said \"the short one\" · queued on"),
        "{text}"
    );
}

/// What was refused in any other way is still the owner's to send.
#[test]
fn refused_words_stay_a_draft() {
    let mut a = page(vec![over("the-one", SessionState::Stopped, 5, "")]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    answered(&mut a, &sent, "no such session");
    assert!(line(&a, 120, 40, "the-one").contains("not sent: no such session"));
    later(&mut a, KeyCode::Down);
    later(&mut a, KeyCode::Up);
    go(&mut a, "the-one");
    assert_eq!(a.assistant.reply_text(), "and the blog");
}

/// The line that says what sending does stays in sight on a card longer than the screen.
#[test]
fn a_long_card_keeps_what_sending_does_in_sight() {
    let mut v = ready(1, "one", "Merge PR #12 now?", "Merge it");
    // Each is shown whole, so the card is longer than the screen.
    let long = |n: usize| format!("Answer {n}: {}", "word and word again ".repeat(30));
    let mut all = vec!["Merge it".to_owned()];
    all.extend((2..=7).map(long));
    v["suggested_answers"] = json!(all);
    v["brief"]["facts"] = json!([]);
    let mut a = paged(open_app(vec![], vec![v], vec![]));
    press(&mut a, KeyCode::Right);
    later(&mut a, KeyCode::Char('1'));
    for (w, h) in [(120, 40), (80, 24)] {
        a.width = w;
        a.page = h as usize - 9;
        press(&mut a, KeyCode::Home);
        for _ in 0..4 {
            assert_eq!(act_line(&a, w, h), "merges #12", "{}", screen(&a, w, h));
            press(&mut a, KeyCode::PageDown);
        }
    }
}

/// Keys at random on the rows of sessions that start, end and leave: words go to the session they
/// were typed at, once, after their 5 seconds, and none is lost.
#[test]
fn words_reach_only_the_session_they_were_typed_at() {
    fn next(s: &mut u64) -> usize {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 8) as usize
    }
    let names = ["aa", "bb", "cc", "dd"];
    let some = |s: &mut u64| -> Vec<FleetSession> {
        let mut out = Vec::new();
        for (n, name) in names.iter().enumerate() {
            match next(s) % 7 {
                0 => {}
                1 | 2 => out.push(busy(name)),
                3 => out.push(asks(name, "Which?")),
                4 => out.push(over(name, SessionState::Failed, n as u64, "Gave up")),
                5 => {
                    let mut off = done(name, 3);
                    off.offline_since = Some(NOW);
                    out.push(off);
                }
                _ => out.push(done(name, n as u64)),
            }
        }
        out
    };
    let on = |a: &App| {
        let lines = lines_of(a, 120, 60);
        names
            .iter()
            .find(|n| lines.iter().any(|l| l.starts_with(&format!("❯   {n} "))))
            .copied()
    };
    let (mut sent, mut back) = (0, 0);
    for seed in 1..60u64 {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut a = page(names.iter().map(|n| done(n, 3)).collect());
        let base: Vec<_> = (a.snap.sessions.iter())
            .filter(|x| !names.contains(&x.info.name.as_str()))
            .cloned()
            .collect();
        go(&mut a, "bb");
        let mut t = Instant::now() + Duration::from_secs(1000);
        let mut held: Vec<(i64, String, Instant)> = Vec::new();
        let (mut typed, mut gone, mut log) = (0, String::new(), Vec::new());
        for _ in 0..70 {
            t += Duration::from_millis([40, 200, 700, 2500][next(&mut s) % 4]);
            let key = match next(&mut s) % 14 {
                0..=3 => KeyCode::Enter,
                4 | 5 => KeyCode::Down,
                6 | 7 => KeyCode::Up,
                8 => KeyCode::Char('u'),
                9 => KeyCode::Tab,
                10 | 11 if !a.assistant.writing() => {
                    let Some(name) = on(&a) else { continue };
                    key_at(&mut a, KeyCode::Char(' '), t);
                    if a.assistant.writing() {
                        typed += 1;
                        a.paste(&format!(" w{typed}_{name}w "), t);
                        log.push(format!("type w{typed} at {name}"));
                    }
                    continue;
                }
                12 => {
                    let mut snap = a.snap.clone();
                    snap.sessions = base.clone();
                    snap.sessions.extend(some(&mut s));
                    a.set_snapshot(snap);
                    reread(&mut a, vec![ask(1, "one", "A?")]);
                    log.push("sessions".into());
                    continue;
                }
                _ => KeyCode::Esc,
            };
            // `esc` out of the page sends at once, as `←` does: tested elsewhere.
            if key == KeyCode::Esc && !a.assistant.writing() {
                continue;
            }
            log.push(format!("{key:?}"));
            for act in a.assistant_tick(t) {
                let Action::AssistantSay {
                    id,
                    session_id,
                    text,
                } = act
                else {
                    panic!("{seed}: {act:?} {log:?}");
                };
                let n = held.iter().position(|(i, x, _)| *i == id && *x == text);
                let (.., since) = held.remove(n.unwrap_or_else(|| panic!("{seed}: {log:?}")));
                assert!(t >= since + Duration::from_secs(5), "{seed}: {log:?}");
                let name = session_id.trim_start_matches("s-");
                // `u` where words are typed is a letter.
                for w in text.split_whitespace().filter(|w| w.contains('_')) {
                    assert!(!gone.contains(w), "{seed}: {w} twice {log:?}");
                    assert!(w.ends_with(&format!("_{name}w")), "{seed}: {text} {log:?}");
                }
                sent += 1;
                match next(&mut s) % 4 {
                    0 => a.assistant_restore(id, text, "no server".into(), false, t),
                    1 => {
                        // Its machine has them: they never come back to be sent again.
                        gone.push_str(&text);
                        a.assistant_queued(id, t);
                    }
                    _ => {
                        gone.push_str(&text);
                        a.assistant_sent(id, t);
                    }
                }
            }
            key_at(&mut a, key, t);
            let now = a.assistant.held_all();
            let new: Vec<_> = (now.iter())
                .filter(|h| !held.iter().any(|o| (o.0, &o.1) == (h.0, &h.1)))
                .cloned()
                .collect();
            assert!(new.len() <= 1, "{seed}: {new:?} {log:?}");
            for (id, text) in new {
                assert_eq!(key, KeyCode::Enter, "{seed}: {log:?}");
                held.push((id, text, t));
            }
            let was = held.len();
            held.retain(|h| now.iter().any(|n| (n.0, &n.1) == (h.0, &h.1)));
            if was > held.len() {
                assert_eq!(
                    (key, was - held.len()),
                    (KeyCode::Char('u'), 1),
                    "{seed}: {log:?}"
                );
                back += 1;
            }
            assert!(a.assistant.on_page(), "{seed}: {log:?}");
            let all = format!("{gone}{}", a.assistant.every_word());
            for n in 1..=typed {
                assert!(all.contains(&format!("w{n}_")), "{seed}: w{n} {log:?}");
            }
        }
    }
    assert!(sent > 60 && back > 10, "{sent} {back}");
}

/// The fleet's lists as the view's loop gets them.
struct Lists {
    incoming: newest::Incoming,
    tx: std::sync::mpsc::Sender<Msg>,
    rx: crate::fleet::view::Inbox,
}

impl Default for Lists {
    fn default() -> Lists {
        let incoming = newest::Incoming::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let rx = (rx, incoming.newest());
        Lists { incoming, tx, rx }
    }
}

impl Lists {
    fn send(&self, m: Msg) {
        self.tx.send(m).unwrap();
    }

    fn come(&mut self, snap: Snapshot) {
        let m = Msg::Listed(self.incoming.arrived(snap));
        self.send(m);
    }

    /// The loop's turn: whether it has a new list.
    fn drain(&self, a: &mut App) -> bool {
        let mut places = coalesce::Coalescer::default();
        drain(a, &mut places, &self.rx, Instant::now())
    }
}

/// A page whose words for the stopped session `the-one` were sent: the words' item, and the
/// session.
fn one_said() -> (App, i64, FleetSession) {
    let mut a = page(vec![
        over("the-one", SessionState::Stopped, 5, ""),
        done("two", 9),
    ]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    // Each key above is two seconds after the last one on this thread.
    let sent = a.assistant_tick(Instant::now() + Duration::from_secs(1_000_000));
    let [Action::AssistantSay { id, .. }] = sent[..] else {
        panic!("{sent:?}");
    };
    let one = a.snap.sessions.iter().find(|s| s.info.name == "the-one");
    let one = one.unwrap().clone();
    (a, id, one)
}

/// `snap` with `one` in the place of `the-one`.
fn with_one(snap: &Snapshot, one: &FleetSession) -> Snapshot {
    let mut snap = snap.clone();
    snap.sessions.retain(|s| s.info.name != "the-one");
    snap.sessions.push(one.clone());
    snap
}

/// `one` with a process.
fn running(one: &FleetSession) -> FleetSession {
    let mut s = one.clone();
    s.info = busy("the-one").info;
    s.info.session_id.clone_from(&one.info.session_id);
    s
}

/// Lists that came while a session was open are taken in at once when it is left, and only the
/// newest is there whole. What became of queued words is told as if each had been seen: also of a
/// session that started and stopped again, or moved away and back, in the meantime.
#[test]
fn lists_missed_while_a_session_was_open_tell_of_queued_words_as_seen_ones_do() {
    let (mut went, mut lost, mut stays) = (0, 0, 0);
    for seed in 1..=120u64 {
        let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut next = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let ((mut seen, id, one), (mut left, ..)) = (one_said(), one_said());
        // The view had the list as it was when the session was opened.
        let mut lists = Lists::default();
        lists.come(seen.snap.clone());
        lists.drain(&mut left);

        let steps = 1 + next(8);
        let queued_at = next(steps + 1);
        let mut log = Vec::new();
        for n in 0..=steps {
            if n == queued_at {
                log.push("queued".to_owned());
                seen.assistant_queued(id, Instant::now());
                lists.send(Msg::AssistantQueued { id });
            }
            if n == steps {
                break;
            }
            let mut s = one.clone();
            if next(2) == 0 {
                s.info = busy("the-one").info;
                s.info.session_id.clone_from(&one.info.session_id);
            }
            if next(6) == 0 {
                s.machine = "mini-2".into();
            }
            if next(6) == 0 {
                s.offline_since = Some(1);
            }
            let listed = next(5) > 0;
            log.push(format!(
                "{listed} {} {:?} {:?}",
                s.machine, s.info.state, s.offline_since
            ));
            let mut snap = seen.snap.clone();
            snap.sessions.retain(|s| s.info.name != "the-one");
            if listed {
                snap.sessions.push(s);
            }
            seen.set_snapshot(snap.clone());
            lists.come(snap);
        }
        lists.drain(&mut left);
        let told = |a: &App| {
            let notes = a.assistant.notes_all();
            let on = a.assistant.last_on_all();
            (notes.iter().map(|n| n.4).collect::<Vec<_>>(), on)
        };
        assert_eq!(told(&left), told(&seen), "{seed}: {log:#?}");
        assert_eq!(left.snap.sessions, seen.snap.sessions);
        match told(&seen).0[..] {
            [] => went += 1,
            [true] => lost += 1,
            _ => stays += 1,
        }
    }
    assert!(
        went > 10 && lost > 10 && stays > 10,
        "{went} {lost} {stays}"
    );
}

#[test]
fn queued_words_stay_when_their_session_was_just_stopped_here() {
    let (mut a, id, one) = one_said();
    let mut lists = Lists::default();
    // Done, with its process still there: only that says it runs.
    let mut up = one.clone();
    up.info.state = SessionState::Done;
    up.info.status = Some(SessionStatus::Idle);
    let up = with_one(&a.snap, &up);
    lists.come(up.clone());
    lists.send(Msg::AssistantQueued { id });
    assert!(lists.drain(&mut a));
    assert_eq!(a.assistant.notes_all().len(), 1);
    // The view shows it stopped at once; the server's next lists don't yet.
    a.mode = ViewMode::State;
    a.select(&RowId::Session(one.info.session_id.clone()));
    assert!(matches!(
        a.handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
            Instant::now()
        ),
        Action::Stop(_)
    ));
    for _ in 0..2 {
        lists.come(up.clone());
        lists.drain(&mut a);
        assert_eq!(a.assistant.notes_all().len(), 1, "it never started");
    }
    // It stopped, and starts with the words.
    lists.come(with_one(&up, &one));
    lists.come(up);
    lists.drain(&mut a);
    assert_eq!(a.assistant.notes_all().len(), 0);
}

#[test]
fn a_session_of_an_offline_machine_has_not_started_with_the_queued_words() {
    let (mut a, id, one) = one_said();
    let mut lists = Lists::default();
    lists.come(with_one(&a.snap, &one));
    lists.send(Msg::AssistantQueued { id });
    let up = running(&one);
    let mut off = up.clone();
    off.offline_since = Some(1);
    lists.come(with_one(&a.snap, &off));
    lists.come(with_one(&a.snap, &one));
    lists.drain(&mut a);
    assert_eq!(a.assistant.notes_all().len(), 1);
    lists.come(with_one(&a.snap, &up));
    lists.come(with_one(&a.snap, &one));
    lists.drain(&mut a);
    assert_eq!(a.assistant.notes_all().len(), 0);
}

#[test]
fn what_left_the_lists_while_a_session_was_open_keeps_its_links_for_the_grace_period() {
    use crate::fleet::view::links::{Links, GRACE};
    let (mut a, _, one) = one_said();
    let links = Links::fixed("http://x");
    a.links = Some(links.clone());
    let mut lists = Lists::default();
    let first = with_one(&a.snap, &one);
    let machine = first.machines.last().unwrap().name.clone();
    lists.come(first.clone());
    lists.drain(&mut a);
    // Both were last used long before the lists that the view didn't look at.
    let long_ago = Instant::now().checked_sub(GRACE * 2).unwrap();
    links.base_at(&one.machine, &one.info.session_id, long_ago);
    links.base_at(&machine, "", long_ago);
    let mut last = first;
    last.sessions.retain(|s| s.info.name != "the-one");
    last.machines.retain(|m| m.name != machine);
    lists.come(last);
    lists.drain(&mut a);
    assert_eq!(links.open_bases().len(), 2, "{:?}", links.open_bases());
}

#[test]
fn the_last_word_of_the_stream_says_whether_it_is_up() {
    let (mut a, ..) = one_said();
    let mut lists = Lists::default();
    let snap = a.snap.clone();
    lists.come(snap.clone());
    assert!(lists.drain(&mut a) && a.connected);
    lists.come(snap.clone());
    lists.send(Msg::Unlisted);
    assert!(lists.drain(&mut a) && !a.connected);
    assert!(!lists.drain(&mut a), "nothing came");
    lists.send(Msg::Unlisted);
    lists.come(snap);
    assert!(lists.drain(&mut a) && a.connected);
}
