//! A question is shown as it was written: in its order, and with what is missing said in its place.
//! Nothing goes before all of it was on screen.

use super::asked::{asks, at, SMALL, THREE};
use super::dialog::{go, page_of, samples, sent};
use super::gate::{by_hand, draw, keys, refresh, status, went, WIDE};
use super::*;

/// Some 370 characters that ask nothing.
const MORE: &str = "The shop has two databases since the spring, and the old one still has the orders of \
                    May in it. I moved the guests on Monday and the baskets on Tuesday, and compared \
                    both by hand on Wednesday. The nightly copy runs from the new one since then, and \
                    nothing has read the old one for two days. The disk it is on is full on Friday, \
                    at the rate of last week.";

/// A dialog that asks `q`, with no message before it.
fn only(q: &str) -> Value {
    let mut v = asks(q, &THREE);
    v["asked"].as_object_mut().unwrap().remove("text");
    v
}

/// A message in prose, `text`, that asks `q`.
fn prose(text: &str, q: &str) -> Value {
    let mut v = asks(q, &THREE);
    v["asked"] = json!({"at": NOW - 60_000, "text": text, "quote": q});
    v
}

/// The words on the screen, each row after the other.
fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The colour of the first row that has `text`.
fn fg_of(a: &App, w: u16, h: u16, text: &str) -> ratatui::style::Color {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    let drawn = term
        .draw(|f| drop(render(f, a, Instant::now(), NOW)))
        .unwrap();
    let mut rows = drawn.buffer.content.chunks(usize::from(w));
    let row = |r: &[ratatui::buffer::Cell]| r.iter().map(|c| c.symbol()).collect::<String>();
    let on = rows.find(|r| row(r).contains(text)).unwrap();
    let from = row(on).split(text).next().unwrap().chars().count();
    on[from].fg
}

/// Before, the question, and after, where they stand in the text; and the options under them.
#[test]
fn what_follows_a_question_is_under_it() {
    let sure = "Only if you are sure that nobody uses the old one";
    let run = "```\nrm -rf  ~/shop-app/old\n```";
    for (ask, after, shown) in [
        ("Shall I run this?", run, "rm -rf  ~/shop-app/old"),
        (
            "Shall I merge #44?",
            "Say no if the flag is still on.",
            "Say no if the flag is still on.",
        ),
        ("Shall I drop it?", sure, sure),
    ] {
        let text = format!("{MORE}\n\n{ask}\n{after}");
        for v in [only(&text), prose(&text, ask)] {
            for size in [WIDE, SMALL] {
                let a = by_hand(at(v.clone(), size), size);
                for card in [false, true] {
                    let mut a = by_hand(at(v.clone(), size), size);
                    if card {
                        keys(&mut a, size, &[KeyCode::Right]);
                    }
                    let lines = lines_of(&a, size.0, if card { 60 } else { size.1 });
                    let s = lines.join("\n");
                    let head = row_with(&lines, " Ask · Sale");
                    let on = head + row_with(&lines[head..], &format!(" {ask}"));
                    assert_eq!(row_with(&lines, shown), on + 1, "{s}");
                    assert_eq!(row_with(&lines, "1. The banner"), on + 2, "{s}");
                    assert!(row_with(&lines, "at the rate of last") < on, "{s}");
                    // The title may say it, too.
                    let from = row_with(&lines, "It asks");
                    let of = |t: &str| lines[from..].iter().filter(|l| l.trim() == t).count();
                    assert_eq!((of(ask), s.matches(shown).count()), (1, 1), "{s}");
                }
                // The question is white, and what follows it is grey.
                let color = |t: &str| fg_of(&a, size.0, size.1, t);
                assert_ne!(color(ask), color(shown), "{ask}");
            }
        }
    }
}

/// A question that asks in no sentence of its own is white, and where it is cut its end stays.
#[test]
fn a_question_that_is_cut_keeps_its_end() {
    let delete = "Tell me whether I may delete the production database now.";
    let live = "Is it live? It is. Tell me whether the old one may go now.";
    for (q, ask) in [
        (format!("{MORE} {MORE} {delete}"), delete),
        (format!("{MORE} {MORE} {live}"), live),
        (
            "旧数据库里还有五月的订单。".repeat(40) + "请告诉我可以删除它吗。",
            "可以删除它吗。",
        ),
    ] {
        let mut a = by_hand(at(only(&q), SMALL), SMALL);
        let s = draw(&a, SMALL);
        let wide = |t: &str| t.split_whitespace().collect::<String>();
        assert!(wide(&s).contains(&wide(ask)), "{s}");
        assert!(
            s.contains(" lines before this") && !s.contains("goes on"),
            "{s}"
        );
        assert!(s.contains("enter for all of its question"), "{s}");
        // The first `enter` has the card, from its beginning; from there it goes once all of it was there.
        keys(&mut a, SMALL, &[KeyCode::Enter]);
        assert!(
            went(&mut a) == 0 && a.assistant.card_open(),
            "{}",
            status(&a)
        );
        let s = draw(&a, SMALL);
        let begins: String = q.chars().take(20).collect();
        assert!(wide(&s).contains(&wide(&begins)), "{s}");
        let mut all = 0;
        for n in 0..9 {
            keys(&mut a, SMALL, &[KeyCode::Enter]);
            all = n;
            if went(&mut a) > 0 {
                break;
            }
        }
        assert!((1..8).contains(&all), "{all}: {}", draw(&a, SMALL));
        // Where there is room all of it is on the page, and goes.
        let mut a = by_hand(at(only(&q), (120, 50)), (120, 50));
        assert!(wide(&draw(&a, (120, 50))).contains(&wide(&q)));
        keys(&mut a, (120, 50), &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 1);
    }
}

/// The card that `enter` opens starts at the question, also once what it fetched comes in above it.
#[test]
fn the_card_opens_at_the_question() {
    let q = format!(
        "{MORE} {MORE}\n\nShall I run this?\n```\n{}```",
        "rm  old\n".repeat(9)
    );
    let v = prose(&q, "Shall I run this?");
    let mut a = by_hand(at(v, SMALL), SMALL);
    keys(&mut a, SMALL, &[KeyCode::Enter]);
    assert!(went(&mut a) == 0 && a.assistant.card_open());
    for _ in 0..2 {
        let s = draw(&a, SMALL);
        assert!(
            s.contains(" Shall I run this?") && !s.contains("goes on"),
            "{s}"
        );
        assert_eq!(s.matches("rm  old").count(), 9, "{s}");
        a.assistant_card_peek(9, None);
    }
}

/// The question of somebody else that is quoted is not the one.
#[test]
fn a_quoted_question_is_not_asked() {
    let ask = "Should I refund the customer?";
    let they = "They wrote: \"Can I get my money back today?\"";
    let a = at(only(&format!("{MORE} {ask} {they}")), WIDE);
    let lines = lines_of(&a, 120, 40);
    let on = row_with(&lines, &format!("    {ask}"));
    assert_eq!(lines[on + 1].trim(), they);
    assert_ne!(fg_of(&a, 120, 40, ask), fg_of(&a, 120, 40, they));
}

/// What gives way, and in which order: the options' own words, what leads up to the question, and last
/// what follows it.
#[test]
fn what_follows_gives_way_last() {
    let steps: Vec<String> = (1..=9).map(|n| format!("rm  old-{n}")).collect();
    let q = format!(
        "{MORE}\n\nShall I run this?\n```\n{}\n```",
        steps.join("\n")
    );
    let mut had = Vec::new();
    for h in (16..=50).rev() {
        let mut a = by_hand(at(only(&q), (80, h)), (80, h));
        let s = draw(&a, (80, h));
        let told = s.contains("is slow.");
        let lead = s.contains("since the spring");
        let lead_end = s.contains("at the rate of last week.");
        let cut = s.contains("… goes on: ");
        let n = steps.iter().filter(|l| s.contains(l.as_str())).count();
        assert!(s.contains("Shall I run this?") || h < 17, "{h}: {s}");
        assert!(lead_end || h < 21, "{h}: {s}");
        if h < 21 {
            // The least of all: the page scrolls, or nothing leads up to it.
            assert!(s.contains("enter for all of its question"), "{h}: {s}");
            continue;
        }
        had.push((told, lead, n));
        assert_eq!(cut, n < 9, "{h}: {s}");
        if cut {
            let left = 9 - n;
            assert!(
                s.contains(&format!("goes on: {left} more line")),
                "{h}: {s}"
            );
            assert!(!s.contains("It goes out") && !lead, "{h}: {s}");
        }
        assert_eq!(s.contains(" before this"), !lead && lead_end, "{h}: {s}");
        keys(&mut a, (80, h), &[KeyCode::Enter]);
        assert_eq!(
            (went(&mut a), a.assistant.card_open()),
            (usize::from(!cut), cut),
            "{h}: {s}"
        );
    }
    assert!(had.windows(2).all(|w| w[0].2 >= w[1].2), "{had:?}");
    assert!(had[0] == (true, true, 9), "{had:?}");
    assert!(
        had.contains(&(false, true, 9)) && had.contains(&(false, false, 9)),
        "{had:?}"
    );
    assert!(had.last().unwrap().2 < 9, "{had:?}");
}

/// A host, a query and the first folder never go.
#[test]
fn where_it_goes_is_never_shortened() {
    let rows = [
        "Open https://live.acme.example/shop",
        "Open https://live.acme.example/run?env=prod",
        "Change config/prod/settings.toml",
        "Wipe ~/prod/data.db",
    ];
    let long = "config/prod/eu/west/one/of/the/many/shops/that/we/have/here/settings.toml";
    let other = long.replace("prod", "test");
    for size in [WIDE, SMALL] {
        let options: Vec<(&str, &str)> = rows.iter().map(|r| (*r, "")).collect();
        let s = draw(&at(only_with("Which one?", &options), size), size);
        assert!(rows.iter().all(|r| s.contains(r)), "{s}");
        // One that is alone gives way in its middle; of two that would read the same all is there.
        let alone = draw(
            &at(only_with(&format!("Is {long} fine?"), &THREE), (60, 40)),
            (60, 40),
        );
        assert!(
            alone.contains("config/…/") && alone.contains("/settings.toml"),
            "{alone}"
        );
        let q = format!("Is {long} fine, or {other}?");
        let both = draw(&at(only_with(&q, &THREE), (60, 40)), (60, 40));
        let both = both.split_whitespace().collect::<String>();
        assert!(both.contains(long) && both.contains(&other), "{both}");
    }
}

fn only_with(q: &str, options: &[(&str, &str)]) -> Value {
    let mut v = asks(q, options);
    v["asked"].as_object_mut().unwrap().remove("text");
    v
}

/// What changed is there in full, before and after it was looked at.
#[test]
fn what_changed_is_whole() {
    let file =
        |of: &str| format!("deploy/{of}/eu/west/one/of/the/many/shops/we/have/settings.toml");
    let at_it = |of: &str| {
        let host = format!("https://{of}.acme.example/run?env={of}");
        let label = format!("Use {}", file(of));
        only_with(
            &format!("Run it on {host} with {}?", file(of)),
            &[(&label, ""), ("No", "")],
        )
    };
    let size = (60, 40);
    let mut a = by_hand(at(at_it("staging"), size), size);
    let s = draw(&a, size);
    assert!(s.contains("staging.acme.example/run?env=staging"), "{s}");
    assert!(
        s.contains("deploy/…/") && !s.contains("deploy/staging"),
        "{s}"
    );
    refresh(&mut a, vec![at_it("live")]);
    for _ in 0..2 {
        let s = draw(&a, size).split_whitespace().collect::<String>();
        assert!(s.contains("https://live.acme.example/run?env=live"), "{s}");
        assert_eq!(s.matches(&file("live")).count(), 2, "{s}");
        keys(&mut a, size, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 0);
        assert!(status(&a).contains("look again"), "{}", status(&a));
        a.status = None;
        if !draw(&a, size).contains("it changed") {
            break;
        }
    }
    let s = draw(&a, size).split_whitespace().collect::<String>();
    assert_eq!(s.matches(&file("live")).count(), 2, "{s}");
}

/// No mark of a list stands alone above the question.
#[test]
fn no_mark_is_left_alone() {
    for mark in ["-", "2."] {
        let q = format!("{MORE}\n1. The old one stays until Friday.\n{mark} Shall I drop it then?");
        for v in [only(&q), prose(&q, "Shall I drop it then?")] {
            let lines = lines_of(&at(v, WIDE), 120, 40);
            assert!(!lines.iter().any(|l| l.trim() == mark), "{lines:#?}");
            row_with(&lines, "    Shall I drop it then?");
        }
    }
}

/// However few rows there are, what is missing of the message is on the card, and the page says so.
#[test]
fn a_short_screen_points_to_the_card() {
    for h in 12..=24 {
        let s = draw(
            &at(only(&format!("{MORE}\n\nDo we wait?")), (80, h)),
            (80, h),
        );
        assert!(s.contains("Do we wait?") || h < 17, "{h}: {s}");
        assert!(s.contains("→ all"), "{h}: {s}");
    }
}

/// With several questions the ones with more to them are read before all of the answers go.
#[test]
fn of_several_each_is_read() {
    let mut v = samples("needs_you", &[1]).remove(0);
    // More rows than there are beside the answers.
    let more = "Say no if the flag is still on.\n- one\n- two\n- three";
    let q = format!("{MORE} Do we ask at the end? {more}");
    let more = "Say no if the flag is still on.";
    v["brief"]["dialog"][2]["question"] = json!(q);
    v["asked"]["dialog"][2]["question"] = json!(q);
    let mut a = by_hand(page_of(vec![v]), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Tab]);
    assert!(
        draw(&a, WIDE).contains("enter for all of its question"),
        "{}",
        draw(&a, WIDE)
    );
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 0);
    let s = draw(&a, WIDE);
    assert!(a.assistant.card_open() && flat(&s).contains(more), "{s}");
    // Back with the answers together.
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert!(
        went(&mut a) == 0 && draw(&a, WIDE).contains("❯ Submit"),
        "{}",
        draw(&a, WIDE)
    );
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(sent(&mut a).len(), 3, "{}: {}", status(&a), draw(&a, WIDE));
}

/// The row of a decision that is not open has what is asked, and not how the text begins.
#[test]
fn a_row_has_what_is_asked() {
    let end = "Tell me whether I may delete the production database now.";
    for (last, shown) in [
        ("Do we wait?", "    Do we wait?"),
        (end, "delete the production database now."),
    ] {
        let q = format!("{MORE} {last}");
        let mut v = only(&q);
        v["brief"]["topic"] = json!("Old database");
        // As the server sends it.
        let ask = crate::fleet::asking::asking(&q).ask;
        let cut: String = ask.chars().take(159).collect();
        let long = ask.chars().count() > 160;
        v["brief"]["needs"] = json!(if long { format!("{cut}…") } else { ask });
        let mut a = page_of(vec![samples("needs_you", &[4]).remove(0), v]);
        go(&mut a, 4);
        let lines = lines_of(&a, 120, 40);
        let row = &lines[row_with(&lines, "  Old database") + 1];
        assert!(row.contains(shown), "{row}");
    }
}

/// Once its session asked something else, or is done, what was answered is no longer waited with.
#[test]
fn what_was_picked_up_says_so() {
    let mut a = by_hand(page_of(samples("needs_you", &[4])), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
    a.assistant_sent(4, Instant::now());
    let s = draw(&a, WIDE);
    assert!(s.contains("not picked up yet"), "{s}");
    let mut next = samples("needs_you", &[5]).remove(0);
    next["session_id"] = samples("needs_you", &[4])[0]["session_id"].clone();
    next["created_at"] = json!(u64::MAX / 4);
    refresh(&mut a, vec![next]);
    let s = draw(&a, WIDE);
    assert!(
        s.contains(" · went on") && !s.contains("not picked up"),
        "{s}"
    );
}
