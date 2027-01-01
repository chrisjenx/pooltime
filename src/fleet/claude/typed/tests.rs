use std::io::Write as _;
use std::path::PathBuf;

use serde_json::json;

use super::*;

const T: &str = "2026-01-01T10:00:00.000Z";

struct File {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl File {
    fn new(rows: &[Value]) -> File {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("s1.jsonl");
        std::fs::write(&path, "").unwrap();
        let f = File { _dir: d, path };
        f.add(rows);
        f
    }

    fn add(&self, rows: &[Value]) {
        let mut f = std::fs::File::options()
            .append(true)
            .open(&self.path)
            .unwrap();
        for r in rows {
            writeln!(f, "{r}").unwrap();
        }
    }

    fn all(&self) -> Read {
        read(&self.path, (0, "", &Open::new()), 0).unwrap()
    }
}

fn typed(id: &str, text: &str) -> Value {
    json!({"type": "user", "uuid": id, "timestamp": T, "origin": {"kind": "human"},
           "promptSource": "typed", "message": {"role": "user", "content": text}})
}

fn with(mut row: Value, key: &str, v: Value) -> Value {
    row[key] = v;
    row
}

fn queued(id: &str, text: &str) -> Value {
    json!({"type": "attachment", "uuid": format!("row-{id}"), "timestamp": T, "attachment": {
        "type": "queued_command", "commandMode": "prompt", "origin": {"kind": "human"},
        "source_uuid": id, "timestamp": "2026-01-01T09:59:00.000Z", "prompt": text}})
}

fn asks(id: &str, questions: &Value) -> Value {
    json!({"type": "assistant", "uuid": format!("a-{id}"), "timestamp": T, "message": {
        "role": "assistant", "content": [{"type": "tool_use", "id": id, "name": "AskUserQuestion",
        "input": {"questions": questions}}]}})
}

fn answers(id: &str, questions: &Value, answers: Value, notes: Value) -> Value {
    json!({"type": "user", "uuid": format!("r-{id}"), "timestamp": T,
           "toolUseResult": {"questions": questions, "answers": answers, "annotations": notes},
           "message": {"role": "user", "content": [
               {"type": "tool_result", "tool_use_id": id, "content": "answered"}]}})
}

fn color() -> Value {
    json!([{"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]}])
}

/// What the owner said with each, as a list gets it.
fn said(r: &Read) -> Vec<Said> {
    let own = |t: &Typed| match t.dialog {
        true => Some(Said {
            text: t.text.clone(),
            asked: t.asked.clone(),
        }),
        false => shape(&t.text, t.pictures),
    };
    r.typed.iter().filter_map(own).collect()
}

fn texts(r: &Read) -> Vec<String> {
    said(r).into_iter().map(|s| s.text).collect()
}

/// Each way in which the owner says something, once, and as they said it.
#[test]
fn all_that_the_owner_types_is_read() {
    let long = format!("{} the end", "a long log ".repeat(3000));
    let image = "[Image: source: /w/pooltime-images/ab12-1.png]";
    let command = |args: &str| {
        let text = format!(
            "<command-message>loop</command-message>\n<command-name>/loop</command-name>\n\
             <command-args>{args}</command-args>"
        );
        let mut row = typed("c", &text);
        row.as_object_mut().unwrap().remove("promptSource");
        row
    };
    for (row, want) in [
        (typed("a", "ok"), "ok"),
        (typed("a", "👍"), "👍"),
        (typed("a", &long), long.as_str()),
        (
            with(typed("a", "later"), "promptSource", "queued".into()),
            "later",
        ),
        (queued("q", "and the shed"), "and the shed"),
        (command("5m look at the shed"), "/loop 5m look at the shed"),
        (typed("a", &format!("like this\n{image}")), "like this"),
        (typed("a", image), "(a picture)"),
        (
            typed("a", "Why does it say [pooltime] here?\n\nI pasted it"),
            "Why does it say [pooltime] here?\n\nI pasted it",
        ),
    ] {
        let got = File::new(&[row]).all();
        assert_eq!(texts(&got), [want]);
    }
    let got = File::new(&[typed("a", image), queued("q", "x")]).all();
    assert_eq!((got.typed[0].pictures, got.typed[0].id.as_str()), (1, "a"));
    assert_eq!(got.typed[1].id, "q", "the id it was queued under");
    assert_eq!(
        got.typed[0].at - got.typed[1].at,
        60_000,
        "when it was typed"
    );
    let key = "ghp_FAKEFAKEFAKE";
    let got = File::new(&[typed("a", &format!("use {key} for it"))]).all();
    assert!(!got.typed[0].text.contains(key));
}

/// What Claude Code, pooltime, another session, a script or a tool put there.
#[test]
fn what_nobody_typed_is_left_out() {
    let t = |text: &str| typed("a", text);
    let row = || t("paint the shed");
    let tool = json!([{"type": "tool_result", "tool_use_id": "x", "content": "paint the shed"}]);
    let from = |kind: &str| with(row(), "origin", json!({"kind": kind}));
    let mut peer = queued("q", "paint the shed");
    peer["attachment"]["origin"]["kind"] = "peer".into();
    let mut task = queued("q", "paint the shed");
    task["attachment"]["commandMode"] = "task-notification".into();
    for row in [
        from("peer"),
        from("task-notification"),
        with(row(), "origin", Value::Null),
        with(row(), "promptSource", "sdk".into()),
        with(row(), "promptSource", "suggestion_accepted".into()),
        with(row(), "promptSource", Value::Null),
        with(row(), "isMeta", true.into()),
        with(row(), "isSidechain", true.into()),
        with(row(), "isCompactSummary", true.into()),
        with(row(), "message", json!({"role": "user", "content": tool})),
        peer,
        task,
        t("[pooltime] This session moved from a to b."),
        t("[pooltime] mini-1 went down at one and was back at two.\n\nYou were in the middle of a turn."),
        t("This session is about to move to another machine. Finish the step."),
        t("<command-name>/usage</command-name>\n<command-args></command-args>"),
        t("<bash-input>rm x</bash-input>"),
        t("  \n"),
        json!({"type": "assistant", "uuid": "a", "timestamp": T, "origin": {"kind": "human"},
               "message": {"role": "assistant", "content": [{"type": "text", "text": "Paint"}]}}),
    ] {
        assert_eq!(
            texts(&File::new(std::slice::from_ref(&row)).all()),
            [] as [&str; 0],
            "{row}"
        );
    }
}

/// What waited for a session to start is one message.
#[test]
fn pooltimes_own_lines_go_and_the_owners_stay() {
    for (text, want) in [
        (
            "[pooltime] This session moved.\npaint it\n\nand the roof",
            "paint it\n\nand the roof",
        ),
        ("paint it\n[pooltime] This session moved.", "paint it"),
        (
            "[pooltime] This session moved from a to b.\n\nWhy did it move? Move it back.",
            "Why did it move? Move it back.",
        ),
    ] {
        assert_eq!(texts(&File::new(&[typed("a", text)]).all()), [want]);
    }
}

#[test]
fn what_is_quoted_is_no_word_of_theirs() {
    for text in [
        "> Red or blue?\n\nBlue",
        "You asked: \"Red or blue?\"\n\nBlue",
    ] {
        let got = File::new(&[typed("a", text)]).all();
        assert_eq!(said(&got)[0].asked.as_deref(), Some("Red or blue?"));
        assert_eq!(texts(&got)[0].trim(), "Blue");
    }
    let got = File::new(&[typed("a", "Blue\n> or not")]).all();
    assert_eq!(
        said(&got),
        [Said {
            text: "Blue\n> or not".into(),
            asked: None
        }]
    );
}

/// Picks, own words, notes, skipped questions; and which of them are the owner's own words.
#[test]
fn answers_in_a_dialog_are_read_with_what_was_asked() {
    let two = json!([
        {"question": "Which color?", "options": [{"label": "Red"}, {"label": "Blue"}]},
        {"question": "Which fruits?", "multiSelect": true,
         "options": [{"label": "Apple, red"}, {"label": "Plum"}]}]);
    let both = "Which color?\nWhich fruits?";
    for (q, given, notes, want, asked, picked) in [
        (
            color(),
            json!({"Which color?": "Blue"}),
            json!({}),
            "Blue",
            "Which color?",
            true,
        ),
        (
            color(),
            json!({"Which color?": "green, please"}),
            json!({}),
            "green, please",
            "Which color?",
            false,
        ),
        (
            color(),
            json!({"Which color?": "Blue"}),
            json!({"Which color?": {"notes": "a dark one"}}),
            "Blue — a dark one",
            "Which color?",
            true,
        ),
        (
            two.clone(),
            json!({"Which color?": "mauve", "Which fruits?": "\"Apple, red\", Plum"}),
            json!({}),
            "mauve\n\"Apple, red\", Plum",
            both,
            true,
        ),
        (
            two,
            json!({"Which color?": "mauve"}),
            json!({}),
            "mauve",
            "Which color?",
            false,
        ),
    ] {
        let f = File::new(&[asks("t1", &q), answers("t1", &q, given, notes)]);
        let got = f.all();
        let [t] = &got.typed[..] else {
            panic!("{got:?}")
        };
        assert_eq!((t.text.as_str(), t.asked.as_deref()), (want, Some(asked)));
        assert_eq!((t.picked, t.dialog, t.id.as_str()), (picked, true, "t1"));
        assert!(t.stood_in.as_deref().unwrap().starts_with("unwritten:"));
    }
    // No answer, one that failed, a subagent's, and a tool that says it had answers.
    let row = || answers("t1", &color(), json!({"Which color?": "Blue"}), json!({}));
    let mut failed = row();
    failed["message"]["content"][0]["is_error"] = true.into();
    for r in [
        answers("t1", &color(), json!({}), json!({})),
        failed,
        with(row(), "isSidechain", true.into()),
        answers("t2", &color(), json!({"Which color?": "Blue"}), json!({})),
    ] {
        assert_eq!(
            texts(&File::new(&[asks("t1", &color()), r]).all()),
            [] as [&str; 0]
        );
    }
}

/// It goes on where it stopped, also between a dialog and its answer, and never skips a row that is
/// still being written.
#[test]
fn a_read_goes_on_where_the_last_one_stopped() {
    let f = File::new(&[typed("a", "one"), asks("t1", &color())]);
    let first = f.all();
    assert_eq!(texts(&first), ["one"]);
    f.add(&[answers(
        "t1",
        &color(),
        json!({"Which color?": "Blue"}),
        json!({}),
    )]);
    let half = typed("b", "two").to_string();
    let mut file = std::fs::File::options().append(true).open(&f.path).unwrap();
    write!(file, "{}", &half[..40]).unwrap();
    let second = read(&f.path, (first.to, &first.mark, &first.open), 0).unwrap();
    assert_eq!(texts(&second), ["Blue"]);
    writeln!(file, "{}", &half[40..]).unwrap();
    let third = read(&f.path, (second.to, &second.mark, &second.open), 0).unwrap();
    assert_eq!(texts(&third), ["two"]);
    assert_eq!(
        texts(&read(&f.path, (third.to, &third.mark, &third.open), 0).unwrap()),
        [] as [&str; 0]
    );
    // Written anew, and longer.
    let anew: Vec<_> = (0..9).map(|i| typed(&i.to_string(), "again")).collect();
    std::fs::write(&f.path, "").unwrap();
    f.add(&anew);
    assert_eq!(
        read(&f.path, (third.to, &third.mark, &third.open), 0)
            .unwrap()
            .typed
            .len(),
        9
    );
    // Only what is newer than the list.
    let at = first.typed[0].at;
    assert_eq!(
        read(&f.path, (0, "", &Open::new()), at + CLOCKS + 1)
            .unwrap()
            .typed
            .len(),
        0
    );
}

#[test]
fn a_lot_is_read_in_parts() {
    let rows: Vec<_> = (0..MAX_ROWS + 5)
        .map(|i| typed(&format!("u{i}"), "x"))
        .collect();
    let f = File::new(&rows);
    let first = f.all();
    assert_eq!((first.typed.len(), first.more), (MAX_ROWS, true));
    let rest = read(&f.path, (first.to, &first.mark, &first.open), 0).unwrap();
    assert_eq!((rest.typed.len(), rest.more), (5, false));
    assert_eq!(rest.typed[0].id, format!("u{MAX_ROWS}"));
}

/// Only the first message of a background session was given to it at its start.
#[test]
fn the_first_words_of_a_background_session_are_its_start() {
    let bg = |id: &str| with(typed(id, "go"), "sessionKind", "bg".into());
    let turn = |row, n: u64| {
        with(
            row,
            "turnPosition",
            json!({"promptIndex": n, "turnIndex": n}),
        )
    };
    let starts = |rows: &[Value]| -> Vec<bool> {
        let read = File::new(rows).all();
        read.typed.iter().map(|t| t.start.is_some()).collect()
    };
    assert_eq!(starts(&[bg("a"), bg("b")]), [true, false]);
    assert_eq!(starts(&[turn(bg("a"), 1), turn(bg("b"), 2)]), [true, false]);
    assert_eq!(
        starts(&[turn(bg("b"), 7)]),
        [false],
        "goes on in a new file"
    );
    assert_eq!(starts(&[typed("a", "go")]), [false], "opened by hand");
}

#[test]
fn claude_code_knows_who_started_a_session() {
    let d = tempfile::tempdir().unwrap();
    let worker = |by: Value, mode: &str| {
        json!({"dispatch": {"createdAt": 1_000_000, "launch": {"mode": mode},
               "env": {"CLAUDE_CODE_LAUNCHED_BY_SESSION_IDS": by}}})
    };
    std::fs::create_dir(d.path().join("daemon")).unwrap();
    let roster = json!({"workers": {
        "a": worker("s-1".into(), "prompt"), "b": worker(",".into(), "prompt"),
        "c": worker("s-1,s-2".into(), "prompt"), "d": worker("s-1".into(), "resume"),
        "e": worker(Value::Null, "prompt")}});
    assert_eq!(started_by(d.path(), "a", 1_000_000), Start::Unknown);
    std::fs::write(d.path().join("daemon/roster.json"), roster.to_string()).unwrap();
    for (job, at, want) in [
        ("a", 1_000_500, Start::Session),
        ("b", 1_000_500, Start::Nobody),
        ("c", 1_000_500, Start::Session),
        ("a", 9_000_000, Start::Unknown),
        ("d", 1_000_500, Start::Unknown),
        ("e", 1_000_500, Start::Unknown),
        ("gone", 1_000_500, Start::Unknown),
    ] {
        assert_eq!(started_by(d.path(), job, at), want, "{job} {at}");
    }
}

/// An answer is read however much came after it, also when the reader was away meanwhile.
#[test]
fn an_answer_is_read_far_from_the_end() {
    let f = File::new(&[asks("t1", &color())]);
    let first = f.all();
    assert_eq!(first.open.len(), 1);
    let blue = || answers("t1", &color(), json!({"Which color?": "Blue"}), json!({}));
    let much = json!({"type": "progress", "text": "x".repeat(3 << 20)});
    f.add(&[blue(), much]);
    let later = read(&f.path, (first.to, &first.mark, &first.open), 0).unwrap();
    assert_eq!(texts(&later), ["Blue"]);
    assert!(later.open.is_empty());
    // By the same ids as from the start, and as before it was written.
    assert_eq!(later.typed, f.all().typed);
    let near = File::new(&[asks("t1", &color()), blue()]).all();
    assert_eq!(later.typed[0].stood_in, near.typed[0].stood_in);
}

#[test]
fn a_refused_dialog_is_not_open_any_more() {
    let mut no = answers("t1", &color(), json!({}), json!({}));
    no["toolUseResult"] = "User rejected tool use".into();
    no["message"]["content"][0]["is_error"] = true.into();
    let read = File::new(&[asks("t1", &color()), no]).all();
    assert!(read.open.is_empty() && read.typed.is_empty());
}

/// Their own messages and answers, and nothing else that a transcript has.
#[test]
fn when_the_owner_wrote_is_told_from_a_row() {
    let at = |row: &Value| wrote_at(row.to_string().as_bytes());
    let t = parse_iso_ms(T);
    assert!(t.is_some());
    let given = json!({"Which color?": "Blue"});
    let answer = answers("q1", &color(), given, json!({}));
    assert_eq!(at(&typed("m1", "It is plugged in")), t);
    assert_eq!(at(&answer), t);
    // By when it was typed, not when it was taken from the queue.
    assert_eq!(
        at(&queued("m2", "Done")),
        parse_iso_ms("2026-01-01T09:59:00.000Z")
    );
    let command = "<command-name>/go</command-name><command-args>on with it</command-args>";
    assert_eq!(
        at(&with(typed("m3", command), "promptSource", Value::Null)),
        t
    );
    let peer = json!({"kind": "peer", "from": "uds:/x"});
    let none = [
        with(typed("n1", "hi"), "origin", peer),
        with(typed("n2", "hi"), "isSidechain", true.into()),
        with(typed("n3", "a summary"), "isCompactSummary", true.into()),
        typed("n4", "<command-name>/model</command-name>"),
        typed("n5", "<bash-input>ls</bash-input>"),
        with(answer.clone(), "isSidechain", true.into()),
        answers("q2", &color(), json!({}), json!({})),
        with(answer, "toolUseResult", "User rejected tool use".into()),
        asks("q3", &color()),
        json!({"type": "user", "uuid": "n6", "timestamp": T, "message": {"role": "user", "content":
            [{"type": "tool_result", "tool_use_id": "b", "content": "\"human\" \"answers\""}]}}),
    ];
    for row in none {
        assert_eq!(at(&row), None, "{row}");
    }
}
