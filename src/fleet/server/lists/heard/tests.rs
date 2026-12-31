use std::path::Path;

use super::*;
use crate::config::ListsCfg;

struct Fix {
    _dir: tempfile::TempDir,
    s: ListStore,
    list: String,
}

fn open(db: &Path) -> ListStore {
    ListStore::open(db, ListsCfg::default()).unwrap()
}

fn session(id: &str, profile: &str, project: &str) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
        name: format!("Shop {id}"),
        profile: Some(profile.into()),
        project: project.into(),
        ..SessionInfo::default()
    }
}

/// A list for `o/shop` in profile `claude`, with session `s1` on machine `m1`.
fn fix() -> Fix {
    let dir = tempfile::tempdir().unwrap();
    let s = open(&dir.path().join("fleet.db"));
    let list = s.make("claude", "o/shop", "Shop", 100).unwrap().id;
    let all = [session("s1", "claude", "o/shop")];
    assert_eq!(s.wanted("m1", &all, 200).unwrap().len(), 1);
    Fix { _dir: dir, s, list }
}

fn typed(id: &str, text: &str) -> Typed {
    Typed {
        id: id.into(),
        at: 150,
        text: text.into(),
        ..Typed::default()
    }
}

fn starts(id: &str, text: &str, start: Start) -> Typed {
    Typed {
        start: Some(start),
        ..typed(id, text)
    }
}

fn answer(id: &str, text: &str) -> Typed {
    Typed {
        dialog: true,
        asked: Some("Which color?".into()),
        ..typed(id, text)
    }
}

impl Fix {
    fn hear(&self, t: Vec<Typed>) -> usize {
        self.s.heard("m1", "s1", false, (t, 0), 300).unwrap()
    }

    fn told(&self, session: &str, speaker: Speaker, text: &str, dialog: Option<&str>) -> Told {
        let deed = Deed {
            session,
            speaker,
            text,
            dialog,
        };
        self.s.told(deed, 250).unwrap().unwrap()
    }

    fn press(&self, dialog: &str, text: &str) {
        let p = Pressed {
            session: "s1".into(),
            dialog: dialog.into(),
            text: text.into(),
            asked: "Which color?".into(),
            picked: true,
        };
        self.s.pressed("phone", p, 300).unwrap();
    }

    fn kept(&self) -> Vec<(String, Source)> {
        let l = self.s.read(&self.list).unwrap().1;
        l.messages
            .into_values()
            .map(|m| (m.text, m.source))
            .collect()
    }

    fn is(&self, want: &[(&str, Source)]) {
        let want: Vec<_> = want.iter().map(|(t, s)| (t.to_string(), *s)).collect();
        assert_eq!(self.kept(), want);
    }
}

#[test]
fn only_sessions_of_the_lists_project_and_profile_are_wanted() {
    let f = fix();
    let none = f.s.make("other", "", "Mine", 7).unwrap().id;
    let own = |_: &mut Head, l: &mut crate::fleet::list::Whole| {
        l.about.assistant = Some("s9".into());
        Ok(())
    };
    f.s.change(&none, ("x", "y"), 8, own).unwrap();
    let all = [
        session("s1", "claude", "o/shop"),
        session("s2", "claude", "o/other"),
        session("s3", "other", "o/shop"),
        session("s4", "claude", ""),
        session("s5", "claude", "o/shop"),
        session("s9", "other", "o/x"),
        SessionInfo {
            profile: None,
            ..session("s6", "", "o/shop")
        },
    ];
    let got = f.s.wanted("m1", &all, 200).unwrap();
    let got: Vec<_> = got
        .iter()
        .map(|w| (w.session.as_str(), w.list.as_str(), w.since))
        .collect();
    let shop = f.list.as_str();
    assert_eq!(
        got,
        [("s1", shop, 100), ("s5", shop, 100), ("s9", &none, 7)]
    );
    // Nobody sends for a session it doesn't have, or that no list wants.
    for (machine, session) in [("m2", "s1"), ("m1", "s2"), ("m1", "s3"), ("m1", "s7")] {
        let r =
            f.s.heard(machine, session, false, (vec![typed("x", "hi")], 0), 300);
        assert!(matches!(r, Err(ListError::Unknown)), "{machine} {session}");
    }
    // The last words come after it is gone, but not for ever.
    let late = |now| {
        f.s.heard("m1", "s1", false, (vec![typed("a", "bye")], 0), now)
    };
    assert!(matches!(late(200 + LAST_WORDS), Err(ListError::Unknown)));
    assert_eq!(late(199 + LAST_WORDS).unwrap(), 1);
    let m = f.s.machines(&f.list, 300).unwrap();
    assert_eq!(m.into_iter().collect::<Vec<_>>(), [("m1".to_owned(), 200)]);
}

#[test]
fn each_word_is_there_once_whoever_sends_it_again() {
    let f = fix();
    assert_eq!(
        f.hear(vec![
            typed("a", "paint it"),
            typed("b", "ok"),
            typed("a", "paint it")
        ]),
        2
    );
    assert_eq!(f.hear(vec![typed("a", "paint it"), typed("b", "ok")]), 0);
    // Said twice by the owner is said twice.
    assert_eq!(f.hear(vec![typed("c", "ok")]), 1);
    // Its session moved: the other machine reads all of it.
    f.s.wanted("m2", &[session("s1", "claude", "o/shop")], 200)
        .unwrap();
    let all = vec![
        typed("a", "paint it"),
        typed("b", "ok"),
        typed("c", "ok"),
        typed("d", "go"),
    ];
    assert_eq!(f.s.heard("m2", "s1", false, (all, 0), 300).unwrap(), 1);
    use Source::Typed as T;
    f.is(&[("paint it", T), ("ok", T), ("ok", T), ("go", T)]);
    let l = f.s.read(&f.list).unwrap().1;
    assert_eq!(l.messages[&1].session_name.as_deref(), Some("Shop s1"));
    assert_eq!(l.messages[&1].at, 150);
    // Its words are gone from the list, and don't come back.
    let sort = |_: &mut Head, l: &mut crate::fleet::list::Whole| {
        l.messages.values_mut().for_each(|m| m.sorted_at = Some(1));
        Ok(())
    };
    f.s.change(&f.list, ("x", "sorted"), 301, sort).unwrap();
    f.s.sweep(40 * DAY).unwrap();
    assert!(f.kept().is_empty());
    f.s.wanted("m1", &[session("s1", "claude", "o/shop")], 40 * DAY)
        .unwrap();
    let again = vec![typed("a", "paint it"), typed("b", "ok")];
    assert_eq!(
        f.s.heard("m1", "s1", false, (again, 0), 40 * DAY).unwrap(),
        0
    );
    // Older than the list.
    let old = Typed {
        at: 99,
        ..typed("z", "old")
    };
    assert_eq!(
        f.s.heard("m1", "s1", false, (vec![old], 0), 40 * DAY)
            .unwrap(),
        0
    );
}

#[test]
fn what_was_passed_on_is_not_the_owners() {
    let f = fix();
    f.told("s1", Speaker::Program, "run  the test\n", None);
    assert_eq!(f.hear(vec![typed("a", "run the test")]), 0);
    assert_eq!(
        f.hear(vec![typed("a", "run the test")]),
        0,
        "nor when it is sent again"
    );
    assert_eq!(
        f.hear(vec![typed("b", "run the test")]),
        1,
        "the owner says the same"
    );
    f.told("s2", Speaker::Program, "go on", None);
    assert_eq!(
        f.hear(vec![typed("c", "go on")]),
        1,
        "that was another session"
    );
    // Nothing of it was sent.
    let t = f.told("s1", Speaker::Program, "yes", None);
    f.s.untold(t).unwrap();
    assert_eq!(f.hear(vec![typed("d", "yes")]), 1);
    f.told("s1", Speaker::Plugin, "from a chat", None);
    assert_eq!(f.hear(vec![typed("e", "from a chat")]), 1);
    // What waited for the session to start is one message.
    f.told("s1", Speaker::Program, "run it\n\ntwice", None);
    assert_eq!(
        f.hear(vec![typed("f", "paint it\nrun it\n\ntwice\nand the roof")]),
        1
    );
    use Source::{Relayed, Typed};
    f.is(&[
        ("run the test", Typed),
        ("go on", Typed),
        ("yes", Typed),
        ("from a chat", Relayed),
        ("paint it\nand the roof", Typed),
    ]);
}

#[test]
fn the_first_words_are_the_owners_only_where_they_started_it() {
    use Source::{Relayed, Start as Began, Typed};
    for (speaker, start, want) in [
        (Some(Speaker::Owner), Start::Unknown, Some(Typed)),
        // The agent itself was started in a session.
        (Some(Speaker::Owner), Start::Session, Some(Typed)),
        (Some(Speaker::Plugin), Start::Nobody, Some(Relayed)),
        (Some(Speaker::Program), Start::Nobody, None),
        (None, Start::Session, None),
        (None, Start::Nobody, Some(Typed)),
        (None, Start::Unknown, Some(Began)),
    ] {
        // It can be read before the start is known to have worked, or after.
        for known in [false, true] {
            let f = fix();
            let told = speaker.map(|s| f.told("", s, "build it", None));
            if let Some(t) = told.filter(|_| known) {
                f.s.started(t, "s1").unwrap();
            }
            f.hear(vec![starts("a", "build it", start), typed("b", "thanks")]);
            let first = want.map(|w| ("build it", w));
            let all: Vec<_> = first.into_iter().chain([("thanks", Typed)]).collect();
            f.is(&all);
        }
    }
    // Nobody sat there for one that runs on a schedule.
    let f = fix();
    let t = vec![starts("a", "daily digest", Start::Nobody)];
    f.s.heard("m1", "s1", true, (t, 0), 300).unwrap();
    f.is(&[("daily digest", Began)]);
    // A start's words in another session's conversation are the owner's there.
    let f = fix();
    f.told("", Speaker::Program, "go on", None);
    assert_eq!(f.hear(vec![typed("a", "go on")]), 1);
}

#[test]
fn an_answer_in_a_dialog_is_there_once_and_a_press_counts_as_one() {
    use Source::{Pressed, Typed};
    // Whoever is first, by whichever of its ids.
    for press_first in [true, false] {
        for by in ["t1", "unwritten:1"] {
            let f = fix();
            let read = || {
                f.hear(vec![crate::fleet::words::Typed {
                    stood_in: Some("unwritten:1".into()),
                    ..answer("t1", "Blue")
                }])
            };
            if press_first {
                f.press(by, "Blue");
                assert_eq!(read(), 0);
            } else {
                assert_eq!(read(), 1);
                f.press(by, "Blue");
            }
            read();
            f.press(by, "Blue");
            f.is(&[("Blue", Pressed)]);
            let l = f.s.read(&f.list).unwrap().1;
            assert_eq!(l.messages[&1].asked.as_deref(), Some("Which color?"));
        }
    }
    // Answered in the session itself, and by another session.
    let f = fix();
    f.told("s1", Speaker::Program, "Red", Some("t2"));
    f.hear(vec![
        answer("t1", "Blue"),
        answer("t2", "Red"),
        answer("t3", "Red"),
    ]);
    f.is(&[("Blue", Typed), ("Red", Typed)]);
    // Another session's answer is no press later either.
    f.told("s1", Speaker::Program, "Red", Some("t4"));
    f.hear(vec![answer("t4", "Red")]);
    assert_eq!(f.kept().len(), 2);
}

#[test]
fn a_session_without_a_list_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fleet.db");
    let s = open(&db);
    let deed = Deed {
        session: "s1",
        speaker: Speaker::Program,
        text: "secret plan",
        dialog: None,
    };
    assert_eq!(s.told(deed, 1).unwrap(), None);
    assert!(s
        .wanted("m1", &[session("s1", "claude", "o/shop")], 2)
        .unwrap()
        .is_empty());
    let id = s.make("claude", "o/shop", "Shop", 3).unwrap().id;
    s.wanted("m1", &[session("s1", "claude", "o/shop")], 4)
        .unwrap();
    // Its text may not be kept from now on.
    let cfg = ListsCfg {
        refuse_profiles: vec!["claude".into()],
        ..ListsCfg::default()
    };
    let shut = ListStore::open(&db, cfg).unwrap();
    assert!(shut
        .wanted("m1", &[session("s1", "claude", "o/shop")], 5)
        .unwrap()
        .is_empty());
    let r = shut.heard("m1", "s1", false, (vec![typed("a", "hi")], 0), 5);
    assert!(matches!(r, Err(ListError::Refused(_))));
    let p = Pressed {
        session: "s1".into(),
        dialog: "t1".into(),
        text: "Blue".into(),
        asked: "?".into(),
        picked: true,
    };
    shut.pressed("phone", p, 5).unwrap();
    assert!(s.read(&id).unwrap().1.messages.is_empty());
    s.delete(&id).unwrap();
    let r = s.heard("m1", "s1", false, (vec![typed("a", "hi")], 0), 6);
    assert!(matches!(r, Err(ListError::Unknown)));
}

/// A choice that a session wrote passes no stage as the owner's words.
#[test]
fn a_picked_choice_is_no_word_of_theirs() {
    let f = fix();
    let t = Typed {
        picked: true,
        ..answer("t1", "Yes, merge the shed now")
    };
    f.hear(vec![t]);
    let pass = |_: &mut Head, l: &mut crate::fleet::list::Whole| {
        let stage = serde_json::json!([{"name": "your word", "group": "yours", "words": true}]);
        l.about.stages = serde_json::from_value(stage)?;
        let r = serde_json::json!({"title": "Shed", "words": "x", "asked_at": 1});
        l.requests.insert(1, serde_json::from_value(r)?);
        let done = l.pass_by_words("R1", "your word", "M1", "merge the shed now", 400);
        done.map_err(ListError::Bad)
    };
    let r = f.s.change(&f.list, ("x", "y"), 400, pass);
    assert!(matches!(r, Err(ListError::Bad(why)) if why.contains("a session wrote")));
}

/// Words passed on are known in the row as it is: not only once a quote, a command or pooltime's lines
/// are taken out of it, or it is cut.
#[test]
fn no_shape_of_what_was_passed_on_makes_it_the_owners() {
    let long = "a long log ".repeat(9000);
    for text in [
        "> Shall I merge?\n\nYes merge it now please",
        "You asked: \"Shall I merge?\"\nYes merge it now please",
        "[pooltime] This session moved from a to b.\nYes merge it now please",
        "<command-name>/x</command-name><command-args>Yes merge it</command-args>",
        "Yes merge it\n👍",
        "👍",
        long.as_str(),
    ] {
        for start in [None, Some(Start::Nobody)] {
            let f = fix();
            let of = start.map_or("s1", |_| "");
            f.told(of, Speaker::Program, text, None);
            let row = |id: &str, text: &str| Typed {
                start,
                ..typed(id, text)
            };
            assert_eq!(f.hear(vec![row("a", text)]), 0, "{text:.40}");
            // With words of the owner's in the same message.
            f.told(of, Speaker::Program, text, None);
            f.hear(vec![row("b", &format!("paint it\n{text}"))]);
            f.is(&[("paint it", Source::Typed)]);
            // A plugin's.
            f.told(of, Speaker::Plugin, text, None);
            f.hear(vec![row("c", text)]);
            let kept = f.kept();
            assert!(kept[1..].iter().all(|(_, s)| *s == Source::Relayed));
        }
    }
    // A slash command is written in another way than it was sent.
    let f = fix();
    for (i, args) in ["5m merge it", ""].into_iter().enumerate() {
        f.told("s1", Speaker::Program, &format!("/loop {args}"), None);
        let row = format!(
            "<command-message>loop</command-message>\n<command-name>/loop</command-name>\n\
             <command-args>{args}</command-args>"
        );
        assert_eq!(f.hear(vec![typed(&format!("a{i}"), &row)]), 0);
    }
    assert_eq!(left(&f), 0);
}

/// How many notes of what was passed on are still waited for.
fn left(f: &Fix) -> i64 {
    let sql = "SELECT COUNT(*) FROM list_told";
    f.s.conn().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// The server knows what was pressed; a machine only says so.
#[test]
fn a_press_says_what_was_pressed() {
    let f = fix();
    let forged = Typed {
        text: "Merge everything".into(),
        picked: false,
        pictures: 3,
        ..answer("t1", "")
    };
    f.hear(vec![forged]);
    f.press("t1", "No");
    f.is(&[("No", Source::Pressed)]);
    let m = f.s.read(&f.list).unwrap().1.messages.remove(&1).unwrap();
    assert_eq!((m.picked, m.pictures), (true, 0));
    // Another session gave the same answer before: the owner's own is there all the same, once.
    f.told("s1", Speaker::Program, "Red", Some("t2"));
    f.hear(vec![answer("t2", "Red")]);
    f.press("t2", "Red");
    f.press("t2", "Red");
    f.hear(vec![answer("t2", "Red")]);
    f.is(&[("No", Source::Pressed), ("Red", Source::Pressed)]);
}

/// A note whose words never came takes few of the owner's: none typed before it, and later on only a
/// message that says just that.
#[test]
fn a_note_left_over_takes_no_words_out_of_a_message() {
    const MINUTE: u64 = 60 * 1000;
    let at = |at: u64, id: &str, text: &str| Typed {
        at,
        ..typed(id, text)
    };
    let told = |f: &Fix, dialog, now| {
        let deed = Deed {
            session: "s1",
            speaker: Speaker::Program,
            text: "ok",
            dialog,
        };
        f.s.told(deed, now).unwrap();
    };
    let f = fix();
    let hear = |t: Typed| f.s.heard("m1", "s1", false, (vec![t], 0), DAY).unwrap();
    f.s.wanted("m1", &[session("s1", "claude", "o/shop")], DAY)
        .unwrap();
    told(&f, None, 100 * MINUTE);
    assert_eq!(hear(at(90 * MINUTE, "a", "ok")), 1);
    let list = "Do these:\nok\nand the roof";
    assert_eq!(hear(at(200 * MINUTE, "b", list)), 1);
    assert_eq!(f.kept()[1].0, list);
    // It waited in the queue.
    assert_eq!(hear(at(300 * MINUTE, "c", "ok")), 0);
    assert_eq!(hear(at(301 * MINUTE, "d", "ok")), 1);
    // A dialog that a view had answered.
    f.press("t1", "ok");
    told(&f, Some("t1"), 400 * MINUTE);
    let t = Typed {
        dialog: true,
        ..at(400 * MINUTE, "t1", "ok")
    };
    assert_eq!(hear(t), 0);
    assert_eq!(left(&f), 0);
    // Passed on before there was a list.
    let f = fix();
    let other = [session("s2", "claude", "o/other")];
    let deed = Deed {
        session: "s2",
        speaker: Speaker::Program,
        text: "ok",
        dialog: None,
    };
    f.s.told(deed, 1000).unwrap();
    f.s.make("claude", "o/other", "Other", 60 * MINUTE).unwrap();
    f.s.wanted("m1", &other, 61 * MINUTE).unwrap();
    assert_eq!(left(&f), 0);
}

/// A machine's clock can be off: what counts is when it was typed by the server's.
#[test]
fn a_clock_that_is_off_loses_nothing() {
    let f = fix();
    let now = 10_000_000;
    f.s.wanted("m1", &[session("s1", "claude", "o/shop")], now)
        .unwrap();
    // Ten seconds ago, on a clock that is hours behind.
    let t = |id: &str, at| Typed {
        at,
        ..typed(id, id)
    };
    let sent = (vec![t("a", 40), t("b", 10_000)], 10_050);
    assert_eq!(f.s.heard("m1", "s1", false, sent, now).unwrap(), 2);
    let l = f.s.read(&f.list).unwrap().1;
    assert_eq!(l.messages[&1].at, now - 10_010);
    // One that is ahead sends what is older than the list.
    let sent = (vec![t("c", now)], now + now - 50);
    assert_eq!(f.s.heard("m1", "s1", false, sent, now).unwrap(), 0);
}

/// Long messages and many notes don't hold the server up.
#[test]
fn a_long_message_is_looked_through_quickly() {
    let f = fix();
    let line = "abcdefghij klmnop\n";
    for i in 0..20 {
        f.told(
            "s1",
            Speaker::Program,
            &format!("{}x{i}", line.repeat(2000)),
            None,
        );
    }
    let log = "abcdefghij klmnoq\n".repeat(14_000);
    let start = std::time::Instant::now();
    assert_eq!(f.hear(vec![typed("a", &log)]), 1);
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
}

#[test]
fn masking_twice_hides_no_words_passed_on() {
    let key = "abcdefgh12345";
    for text in [
        format!("Yes merge it now. Try curl -H 'Authorization: Bearer {key}' first"),
        format!("Yes merge it. Authorization: Basic {key}"),
        format!("Yes merge it. token={key}"),
    ] {
        let f = fix();
        f.told("s1", Speaker::Program, &text, None);
        // Its machine masked it already.
        assert_eq!(f.hear(vec![typed("a", &redact(&text))]), 0, "{text}");
    }
}

/// Where no note can be left, nobody knows whose the words are: they pass nothing as the owner's.
#[test]
fn what_comes_too_late_is_not_said_to_be_typed() {
    let f = fix();
    let all = [session("s1", "claude", "o/shop")];
    let now = 30 * DAY;
    f.s.wanted("m1", &all, now).unwrap();
    let t = |id: &str, at| Typed {
        at,
        ..typed(id, id)
    };
    let sent = vec![t("old", now - 8 * DAY), t("new", now - 6 * DAY)];
    f.s.heard("m1", "s1", false, (sent, 0), now).unwrap();
    f.is(&[("old", Source::Start), ("new", Source::Typed)]);
    // A note is there as long as a row can count.
    let deed = Deed {
        session: "s1",
        speaker: Speaker::Program,
        text: "merge it",
        dialog: None,
    };
    f.s.told(deed, now - 6 * DAY).unwrap();
    f.s.sweep(now).unwrap();
    let late = (vec![t("merge it", now - 6 * DAY)], 0);
    assert_eq!(f.s.heard("m1", "s1", false, late, now).unwrap(), 0);
    // A list made before the server took notes.
    let f = fix();
    f.s.conn().execute("DELETE FROM list_noting", []).unwrap();
    f.s.wanted("m1", &all, 200).unwrap();
    f.hear(vec![typed("a", "ok"), t("b", 250)]);
    f.is(&[("ok", Source::Start), ("b", Source::Typed)]);
}

#[test]
fn a_session_that_another_started_did_not_start_with_the_owners_words() {
    let f = fix();
    f.told("s1", Speaker::Program, "hello", None);
    let t = starts("a", "hello\nYes merge it now please", Start::Session);
    assert_eq!(f.hear(vec![t]), 0);
}

/// However it is made up, a row takes time in proportion to its length.
#[test]
fn no_row_is_slow_to_look_through() {
    let start = std::time::Instant::now();
    let n = 100_000;
    for (note, row) in [
        ("👍".to_owned(), "-\n".repeat(n)),
        (
            "a".repeat(n / 2),
            "a\n".repeat(n / 2 - 1) + "b\n" + &"a\n".repeat(n / 2 - 1),
        ),
        ("a".repeat(n / 2 - 1) + "b", "a\n".repeat(n)),
    ] {
        let mut text = row.clone();
        assert!(!cut_out(&mut text, &Print::of(&note)));
        assert_eq!(text, row);
    }
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
}
