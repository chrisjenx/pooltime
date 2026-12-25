//! Every session of a project is on its page, once, and can be written to from there whatever it
//! does: working, done, failed, stopped, idle.

use super::*;

use crate::fleet::proto::{Activity, ActivityKind};
use crate::fleet::view::ui::{AMBER, GREY, RED};

const MIN: u64 = 60_000;

/// A session of the shop that stopped `min` minutes ago and said `last`.
fn over(name: &str, state: SessionState, min: u64, last: &str) -> FleetSession {
    let mut s = done_session(&format!("s-{name}"), vec![], None);
    s.info.name = name.into();
    s.info.project = SHOP.into();
    s.info.state = state;
    s.info.finished_at = Some(NOW - min * MIN);
    s.info.created_at = Some(NOW - (min + 60) * MIN);
    s.info.detail = (!last.is_empty()).then(|| last.to_owned());
    s
}

fn done(name: &str, min: u64) -> FleetSession {
    over(name, SessionState::Done, min, "All of it is done.")
}

fn busy(name: &str) -> FleetSession {
    let mut s = done(name, 0);
    s.info.state = SessionState::Working;
    s.info.status = Some(SessionStatus::Busy);
    s
}

fn asks(name: &str, question: &str) -> FleetSession {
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
fn page(sessions: Vec<FleetSession>) -> App {
    paged(open_app(sessions, vec![ask(1, "one", "A?")], vec![]))
}

/// The cursor on what `row` is part of, with the section it is in open.
fn go(a: &mut App, row: &str) {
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

fn line(a: &App, w: u16, h: u16, text: &str) -> String {
    let lines = lines_of(a, w, h);
    lines[row_with(&lines, text)].clone()
}

/// The first words of the rows under heading `name`, at 120 columns.
fn under(a: &App, name: &str) -> Vec<String> {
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

fn say_here(a: &mut App, text: &str) {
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
    a.set_snapshot(snap);
    reread(&mut a, vec![ask(1, "one", "A?")]);
    let l = line(&a, 120, 40, "the-one");
    assert!(l.contains("laptop is offline"), "{l}");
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

const QUEUED: &str = "the reply is queued but the session did not restart (no such job); it is \
                      sent when the session next starts";

/// What the machine said of the words that were sent, as it comes in.
fn answered(a: &mut App, sent: &[Action], error: &str) {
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

/// The snapshot from before the words were queued says nothing of whether they went.
#[test]
fn a_queued_row_waits_for_a_newer_look_at_its_session() {
    let mut a = page(vec![busy("the-one"), done("two", 9)]);
    go(&mut a, "the-one");
    say_here(&mut a, "and the blog");
    later(&mut a, KeyCode::Enter);
    let sent = held_out(&mut a);
    answered(&mut a, &sent, QUEUED);
    a.assistant_tick(Instant::now());
    assert!(line(&a, 120, 40, "the-one").contains("queued on laptop"));
    changed(&mut a, "the-one", |s| {
        s.info = over("the-one", SessionState::Stopped, 5, "").info
    });
    assert!(line(&a, 120, 40, "the-one").contains("queued on laptop"));
    changed(&mut a, "the-one", |s| s.info = busy("the-one").info);
    assert!(!line(&a, 120, 40, "the-one").contains("queued on laptop"));
}

/// Its session left or is on another machine: the words can't go any more, which is said, and they
/// are there to read, to take up again or to clear.
#[test]
fn queued_words_that_cannot_go_are_the_owners_again() {
    let left = |a: &mut App| {
        let mut snap = a.snap.clone();
        snap.sessions.retain(|s| s.info.name != "the-one");
        a.set_snapshot(snap);
    };
    let moved = |a: &mut App| {
        let mut snap = a.snap.clone();
        for s in snap
            .sessions
            .iter_mut()
            .filter(|s| s.info.name == "the-one")
        {
            s.machine = "mini-2".into();
            // It runs there, without them.
            s.info = busy("the-one").info;
        }
        a.set_snapshot(snap);
    };
    let ways: [&dyn Fn(&mut App); 2] = [&left, &moved];
    for lose in ways {
        let lost = || {
            let mut a = queued();
            lose(&mut a);
            a.assistant_tick(Instant::now());
            reread(&mut a, vec![ask(1, "one", "A?")]);
            go(&mut a, "the-one");
            a
        };
        let a = lost();
        for (w, h) in [(120, 40), (80, 24)] {
            let whole = screen(&a, w, h);
            let text = whole.clone();
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                text.contains("queued on laptop, but the session is")
                    && text.contains("no longer there"),
                "{whole}"
            );
            assert!(text.contains("and the blog"), "{text}");
        }
        assert!(
            a.assistant_footer(80).contains("space take them up again"),
            "{}",
            a.assistant_footer(80)
        );
        let quit = a.assistant_unsent().join(" ");
        assert!(
            quit.contains("no longer there") && quit.contains("and the blog"),
            "{quit}"
        );
        // Taken up again they are a draft, and `esc` keeps them.
        let mut a = lost();
        later(&mut a, KeyCode::Char(' '));
        assert!(a.assistant.writing());
        assert_eq!(a.assistant.reply_text(), "and the blog");
        later(&mut a, KeyCode::Esc);
        assert_eq!(a.assistant.reply_text(), "and the blog");
        assert!(screen(&a, 120, 40).contains("no longer there · copied"));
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
        text.contains("queued on laptop, but the session is no longer there"),
        "{text}"
    );
    assert!(
        text.contains("\"one more\" · queued on mini-2 · goes when"),
        "{text}"
    );
    assert!(text.contains("and the blog"), "{text}");
    // Back on the first machine the first is queued again, and the other lost.
    put(&mut a, Some("laptop"));
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("\"and the blog\" · queued on laptop · goes when"),
        "{text}"
    );
    assert!(
        text.contains("queued on mini-2, but the session is no longer there"),
        "{text}"
    );
}

/// `space` copies: the note stays until the copy was delivered, and `enter` says where the words are
/// queued still.
#[test]
fn a_copy_leaves_its_note_until_it_is_delivered() {
    let copied = || {
        let mut a = queued();
        say_here(&mut a, "draft");
        press(&mut a, KeyCode::Esc);
        put(&mut a, None);
        go(&mut a, "the-one");
        assert_eq!(a.assistant.reply_text(), "draft");
        later(&mut a, KeyCode::Char(' '));
        assert_eq!(a.assistant.reply_text(), "and the blog\ndraft");
        later(&mut a, KeyCode::Esc);
        // Once is enough.
        later(&mut a, KeyCode::Char(' '));
        later(&mut a, KeyCode::Esc);
        assert_eq!(a.assistant.reply_text(), "and the blog\ndraft");
        assert_eq!(act_line(&a, 120, 40), "");
        a
    };
    let mut a = copied();
    put(&mut a, Some("laptop"));
    assert_eq!(act_line(&a, 120, 40), "also queued on laptop");
    later(&mut a, KeyCode::Enter);
    let (id, text) = said(&held_out(&mut a));
    assert_eq!(text, "and the blog\ndraft");
    assert!(screen(&a, 120, 40).contains("queued on laptop · goes when it next starts · copied"));
    a.assistant_sent(id, Instant::now());
    assert!(!screen(&a, 120, 40).contains("queued on laptop"));
    // With the copy cleared the note is as it was.
    let mut a = copied();
    a.handle_key(
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        Instant::now(),
    );
    assert_eq!(a.assistant.reply_text(), "");
    let text = screen(&a, 120, 40);
    assert!(
        text.contains("no longer there") && !text.contains("copied"),
        "{text}"
    );
    later(&mut a, KeyCode::Char(' '));
    assert_eq!(a.assistant.reply_text(), "and the blog");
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

/// The words kept of a question that went are no note's, and no copy touches them.
#[test]
fn kept_words_outlive_a_note_and_its_copy() {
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
        text.contains("queued on laptop, but the session is no longer there"),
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

/// Queueing, refusals, deliveries, moves, questions that go and keys, in any order: every word the
/// owner typed is in a draft, held, in a note, delivered, or cleared by them, and the lines at the
/// end have all that did not arrive.
#[test]
fn no_word_is_lost_in_any_order() {
    fn next(s: &mut u64) -> usize {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        (*s >> 8) as usize
    }
    const SEEDS: u64 = 120;
    let sid = three(3)["session_id"].as_str().unwrap().to_owned();
    let (mut queues, mut copies, mut clears, mut runs) = (0, 0, 0, 0);
    for seed in 1..SEEDS {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut one = over("one", SessionState::Stopped, 5, "");
        one.info.session_id = sid.clone();
        let mut a = paged(open_app(
            vec![one, over("the-one", SessionState::Stopped, 5, "")],
            vec![three(3)],
            vec![],
        ));
        let mut t = Instant::now() + Duration::from_secs(1000);
        let (mut typed, mut gone, mut out, mut log) = (0, String::new(), Vec::new(), Vec::new());
        for _ in 0..90 {
            t += Duration::from_millis([200, 700, 2500, 6000][next(&mut s) % 4]);
            let before = a.assistant.notes_all();
            let mut looked = false;
            let mut delivered = false;
            let op = next(&mut s) % 20;
            let mut key = None;
            match op {
                0..=3 => key = Some(KeyCode::Enter),
                4 => key = Some(KeyCode::Down),
                5 => key = Some(KeyCode::Up),
                6 => key = Some(KeyCode::Char('u')),
                7 => key = Some(KeyCode::Char('x')),
                8 => key = Some(KeyCode::Esc),
                9 => key = Some(KeyCode::Char('1')),
                10 => key = Some(KeyCode::Tab),
                11..=13 => {
                    if !a.assistant.writing() {
                        key_at(&mut a, KeyCode::Char(' '), t);
                    }
                    if a.assistant.writing() {
                        typed += 1;
                        a.paste(&format!(" w{typed}_ "), t);
                    }
                    log.push(format!("type {typed}"));
                }
                14..=16 if !out.is_empty() => {
                    let (id, text): (i64, String) = out.remove(0);
                    let how = next(&mut s) % 6;
                    log.push(format!("{how} for {id} {text:?}"));
                    match how {
                        0 => a.assistant_restore(id, text, "no server".into(), false, t),
                        1 => a.assistant_restore(id, text, "no answer".into(), true, t),
                        2 => {
                            gone.push_str(&text);
                            delivered = true;
                            a.assistant_sent(id, t);
                        }
                        _ => {
                            queues += 1;
                            a.assistant_queued(id, t);
                        }
                    }
                }
                17 | 18 => {
                    let mut snap = a.snap.clone();
                    let (name, id) =
                        [("one", sid.as_str()), ("the-one", "s-the-one")][next(&mut s) % 2];
                    snap.sessions.retain(|x| x.info.session_id != id);
                    let on = ["laptop", "mini-2"][next(&mut s) % 2];
                    let how = next(&mut s) % 6;
                    if how > 0 {
                        let mut x = match how {
                            1 => busy(name),
                            _ => over(name, SessionState::Stopped, 5, ""),
                        };
                        x.info.session_id = id.into();
                        x.machine = on.into();
                        snap.sessions.push(x);
                    }
                    looked = true;
                    log.push(format!("{name} {how} on {on}"));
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
                key_at(&mut a, key, t);
                if !a.assistant.on_page() {
                    key_at(&mut a, KeyCode::Enter, t);
                }
            }
            for act in a.assistant_tick(t) {
                match act {
                    Action::AssistantSay { id, text, .. }
                    | Action::AssistantAnswer { id, text, .. } => out.push((id, text)),
                    _ => {}
                }
            }
            let after = a.assistant.notes_all();
            if op == 11 {
                copies += usize::from(screen(&a, 120, 60).contains("· copied"));
            }
            let went = before.iter().filter(|n| !after.iter().any(|o| o.0 == n.0));
            let mut rest = Vec::new();
            for n in went {
                let (_, session, on, text) = n;
                let runs_there = looked
                    && a.snap.sessions.iter().any(|x| {
                        let i = &x.info;
                        let there = on.is_empty() || x.machine == *on;
                        i.session_id == *session && there && i.status.is_some()
                    });
                let x = key == Some(KeyCode::Char('x'));
                if !(runs_there || x || delivered) {
                    rest.push(n);
                    continue;
                }
                runs += usize::from(runs_there);
                clears += usize::from(x);
                gone.push_str(text);
            }
            // A copy of it was in one that went.
            for n in rest {
                let mut words = n.3.split_whitespace().filter(|w| w.ends_with('_'));
                assert!(
                    looked && words.all(|w| gone.contains(w)),
                    "{seed}: {n:?} {log:?}"
                );
            }
            for n in &after {
                let known = |o: &(u64, String, String, String)| o.2.is_empty() && o.3 == n.3;
                let same = before.iter().all(|o| o.0 != n.0 || o == n || known(o));
                assert!(same, "{seed}: {n:?} changed {log:?}");
            }
            let (all, quit) = (a.assistant.every_word(), a.assistant_unsent().join("\n"));
            for w in (1..=typed).map(|n| format!("w{n}_")) {
                assert!(
                    all.contains(&w) || gone.contains(&w),
                    "{seed}: {w} {log:#?}"
                );
                assert!(
                    quit.contains(&w) || gone.contains(&w),
                    "{seed}: {w} at the end {quit} {log:#?}"
                );
            }
        }
    }
    let all = [queues, copies, clears, runs];
    assert!(all.iter().all(|n| *n > 2), "{all:?}");
}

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
