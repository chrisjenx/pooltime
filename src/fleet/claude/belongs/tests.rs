use pooltime_plugin::QuestionOption;
use serde_json::json;

use super::*;

const PRICES: &str = "Here is what changes on the price list:\n\n| Bread | Now | New |\n|---|---|---|\n\
    | Rye loaf | 4.00 | 4.50 |\n| Wheat loaf | 3.00 | 3.20 |\n\nFlour went up by a tenth in autumn, and the rye \
    loaf has made a loss since. Two other bakeries in the street ask 4.80 for theirs.";
const ASK_PRICES: &str =
    "May the rye loaf cost 4.50 and the wheat loaf 3.20 from Monday on, as flour went up?";

/// Long, laid out, and about nothing that is asked.
fn report() -> String {
    format!(
        "The new oven software is in review and nothing is live yet.\n\n- **Timer:** fixed and tested.\n\
         - **Door sensor:** two tests still fail, and I look at them next.\n- **Lamp:** waits for a part.\n\n\
         When the review is through I merge it, watch one night of baking and clean up my branches. {}",
        "There is nothing for you to do. ".repeat(6)
    )
}

/// What a session writes in an hour of work.
fn notes(n: usize) -> Vec<String> {
    let things = ["timer", "door", "lamp", "fan", "tray"].iter().cycle();
    let one = |(i, thing): (usize, &&str)| {
        format!("The oven test {i} fails on the old code, as it should. I fix the {thing} and run it again.")
    };
    things.take(n).enumerate().map(one).collect()
}

fn question(text: &str) -> Question {
    let option = |label: &str, about: &str| QuestionOption {
        label: label.into(),
        description: Some(about.into()),
        ..QuestionOption::default()
    };
    let print = "I print the new price list for both loaves.";
    let print = if text.contains("loaf") { print } else { "" };
    Question {
        question: text.into(),
        options: vec![option("Yes", print), option("Only rye", "")],
        ..Question::default()
    }
}

fn owner(words: &str) -> Value {
    json!({"type": "user", "origin": {"kind": "human"}, "timestamp": "2026-01-02T10:00:00Z",
           "message": {"content": words}})
}

fn says(words: &str) -> Value {
    json!({"type": "assistant", "timestamp": "2026-01-02T10:01:00Z", "cwd": "/w/shop",
           "message": {"stop_reason": "tool_use", "content": [{"type": "text", "text": words}]}})
}

fn ended(words: &str) -> Value {
    let mut row = says(words);
    row["message"]["stop_reason"] = json!("end_turn");
    row
}

fn works() -> [Value; 2] {
    [
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "r", "name": "Bash", "input": {"command": "ls"}}]}}),
        json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "r", "content": "bread"}]}}),
    ]
}

/// Each said, and worked on after.
fn working(all: &[String]) -> Vec<Value> {
    let one = |m: &String| [vec![says(m)], works().to_vec()].concat();
    all.iter().flat_map(one).collect()
}

fn of(rows: &[Value], asks: &[&str]) -> Vec<Belongs> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.jsonl");
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(&path, text).unwrap();
    let dialog = OpenQuestion {
        tool_use_id: "d1".into(),
        questions: asks.iter().map(|q| question(q)).collect(),
        at: None,
    };
    read(&path, &dialog, |_| true).unwrap()
}

/// The message that belongs to `ask` after `rows`; empty: none.
fn message(rows: &[Value], ask: &str) -> String {
    let all = of(rows, &[ask]);
    all.into_iter().next().unwrap_or_default().said
}

#[test]
fn a_question_that_points_further_up_has_that_message_whole() {
    let answers: Vec<String> = (1..=10)
        .map(|n| {
            let more = "It is on its way to you. ".repeat(12);
            format!(
                "**{n}. Order {n}.** \"Where is my bread?\"\n> Sorry, order {n} is late. {more}"
            )
        })
        .collect();
    let answers = format!(
        "Ten answers to customers, word for word:\n\n{}",
        answers.join("\n\n")
    );
    let answers = answers.trim();
    let mut rows = vec![owner("show me ten"), says(answers)];
    rows.extend(works());
    rows.push(says("I ask now."));
    assert_eq!(message(&rows, "Are the ten answers above right?"), answers);
    // Behind 25 more notes, more than a peek has in `said`.
    let asked = format!("{PRICES}\n\nShall I print the new list?");
    let mut rows = vec![owner("raise the prices"), says(&asked)];
    rows.extend(working(&notes(25)));
    let got = of(&rows, &[&format!("As in my message above: {ASK_PRICES}")]);
    assert_eq!(got[0].said, asked);
    assert!(got[0].at.is_some());
}

#[test]
fn after_an_hour_of_work_none_of_its_notes_are_with_the_question() {
    let some = notes(15);
    for before in [
        some.clone(),
        [vec![report()], some[..3].to_vec()].concat(),
        [some.clone(), vec![report()]].concat(),
        vec![report(), "No response requested.".into()],
        vec![format!("{} Any wishes?", report()), some[0].clone()],
    ] {
        let rows = [vec![owner("raise the prices")], working(&before)].concat();
        assert_eq!(of(&rows, &[ASK_PRICES]), [], "{:?}", before.last());
    }
    // And only what belongs, where there is something.
    let asked = format!("{PRICES}\n\nShall I print the new list?");
    for after in [
        vec![],
        some[..4].to_vec(),
        vec!["No response requested.".into()],
    ] {
        let all = [vec![report()], some.clone(), vec![asked.clone()], after].concat();
        let rows = [vec![owner("raise the prices")], working(&all)].concat();
        assert_eq!(message(&rows, ASK_PRICES), asked);
    }
}

#[test]
fn a_question_with_nothing_to_it_has_nothing() {
    assert_eq!(of(&[owner("ask me")], &[ASK_PRICES]), []);
    assert_eq!(of(&[], &["Is the tone right?"]), []);
    let rows = [owner("ask me"), says("I ask now.")];
    assert_eq!(of(&rows, &["Is the tone right, as I said above?"]), []);
}

#[test]
fn one_that_puts_the_same_to_the_owner_goes_before_a_later_report() {
    let asked = format!("{PRICES} Is that right?");
    let all = [asked.clone(), notes(1).remove(0), report()];
    assert_eq!(message(&working(&all), ASK_PRICES), asked);
    let all = [vec![asked], notes(15), vec![PRICES.to_owned()]].concat();
    assert_eq!(message(&working(&all), ASK_PRICES), PRICES);
}

#[test]
fn a_report_that_ended_its_turn_is_not_for_the_question_unless_it_asks() {
    let about = format!(
        "{PRICES} The rye loaf at 4.50 and the wheat loaf at 3.20 stand on it from Monday on."
    );
    let asks = format!("{about} Shall I print it?");
    assert_eq!(message(&[owner("go"), ended(&about)], ASK_PRICES), "");
    assert_eq!(message(&[owner("go"), ended(&asks)], ASK_PRICES), asks);
    assert_eq!(message(&[owner("go"), says(&about)], ASK_PRICES), about);
}

/// What came before their last word is over: typed, or the answer to a dialog. A dialog that was only
/// closed, a note of pooltime's and an interruption are no words of theirs.
#[test]
fn it_begins_at_the_owners_last_word() {
    let result = |more: Value| {
        let mut row = json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "t0", "content": "x"}]}});
        row["toolUseResult"] = more;
        row
    };
    let over = [
        owner("something else now"),
        result(json!({"answers": {"First?": "Yes"}})),
    ];
    for row in over {
        assert_eq!(message(&[says(PRICES), row], ASK_PRICES), "");
    }
    let goes_on = [
        result(json!("closed")),
        result(json!({"answers": {}})),
        owner("[pooltime] This session moved from a to b."),
        owner("[Request interrupted by user]"),
    ];
    for row in goes_on {
        assert_eq!(
            message(&[owner("go"), says(PRICES), row.clone()], ASK_PRICES),
            PRICES,
            "{row}"
        );
    }
    let mut side = says(PRICES);
    side["isSidechain"] = json!(true);
    let mut failed = says(PRICES);
    failed["isApiErrorMessage"] = json!(true);
    assert_eq!(message(&[side, failed], ASK_PRICES), "");
}

#[test]
fn it_is_found_behind_a_long_stretch_of_work() {
    let noise = json!({"type": "x", "pad": ".".repeat(500_000)});
    let mut rows = vec![owner("raise the prices"), says(PRICES)];
    rows.extend(vec![noise; 8]);
    rows.push(says("I ask now."));
    assert_eq!(message(&rows, ASK_PRICES), PRICES);
}

#[test]
fn each_question_of_a_dialog_has_its_own() {
    let rows = [owner("go"), says(PRICES)];
    let got = of(
        &rows,
        &[
            "Which day does the holiday calendar begin for all three bakers?",
            ASK_PRICES,
        ],
    );
    assert_eq!((got[0].said.as_str(), got[1].said.as_str()), ("", PRICES));
}

#[test]
fn pictures_and_files_are_there_where_they_are_named_or_a_look_is_asked_about() {
    let first = |rows: &[Value], ask: &str| {
        let got = of(rows, &[ask]).into_iter().next().unwrap_or_default();
        got.shown.into_iter().map(|s| s.target).collect::<Vec<_>>()
    };
    let shows = "The [oven](/w/shop/oven.png) and the [shelf](/w/shop/shelf.png) as they are.";
    let rows = [vec![owner("go"), says(shows)], works().to_vec()].concat();
    let (oven, shelf) = ("/w/shop/oven.png", "/w/shop/shelf.png");
    assert!(first(&rows, ASK_PRICES).is_empty(), "not about them");
    assert_eq!(
        first(&rows, "Which look should the shop get?"),
        [oven, shelf]
    );
    let named = format!("Is the order in shelf.png right? {ASK_PRICES}");
    assert_eq!(first(&rows, &named), [shelf]);
    // Those of the message, by a path from its folder too; a web address is no file.
    let with = format!("{PRICES}\n\nAll of it: [prices](docs/prices.md), [shelf]({shelf}), [the mill](https://example.com/a.png)");
    let rows = [owner("go"), says(&with)];
    assert_eq!(first(&rows, ASK_PRICES), ["/w/shop/docs/prices.md", shelf]);
}

#[test]
fn a_credential_in_it_is_hidden() {
    let with = format!("{PRICES} The key is sk-ant-api03-{}.", "a1B2".repeat(20));
    let got = message(&[owner("go"), says(&with)], ASK_PRICES);
    assert!(
        got.contains(crate::fleet::claude::peek::HIDDEN) && !got.contains("a1B2a1B2"),
        "{got}"
    );
}

/// Two dialogs at once: the answer to the other one takes nothing away from the open one.
#[test]
fn it_ends_where_the_dialog_was_opened() {
    let opens = |id: &str| {
        json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": TOOL, "input": {"questions": []}}]}})
    };
    let answer = json!({"type": "user", "toolUseResult": {"answers": {"Other?": "Yes"}},
        "message": {"content": [{"type": "tool_result", "tool_use_id": "d2", "content": "Yes"}]}});
    let rows = [owner("go"), says(PRICES), opens("d1"), opens("d2"), answer];
    assert_eq!(message(&rows, ASK_PRICES), PRICES);
    assert_eq!(
        message(&[owner("go"), opens("d1"), says(PRICES)], ASK_PRICES),
        ""
    );
}

/// What waited for its turn is the owner's word where they wrote it; a row written twice is one.
#[test]
fn a_queued_note_and_a_row_written_again_are_not_the_owners_word() {
    let queued = |text: &str| {
        json!({"type": "attachment", "uuid": text, "timestamp": "2026-01-02T10:02:00Z",
               "attachment": {"type": "queued_command", "prompt": text, "commandMode": "prompt",
                              "origin": {"kind": "human"}}})
    };
    let note = queued("[pooltime] This session moved from a to b.");
    assert_eq!(message(&[says(PRICES), note], ASK_PRICES), PRICES);
    assert_eq!(
        message(&[says(PRICES), queued("something else")], ASK_PRICES),
        ""
    );
    let mut first = owner("go");
    first["uuid"] = json!("u1");
    assert_eq!(
        message(&[first.clone(), says(PRICES), first], ASK_PRICES),
        PRICES
    );
    for flag in ["isMeta", "isCompactSummary"] {
        let mut row = owner("This session is being continued");
        row[flag] = json!(true);
        assert_eq!(message(&[says(PRICES), row], ASK_PRICES), PRICES, "{flag}");
    }
}

/// What Claude Code keeps of a text right before a tool: the thinking, which is empty, and a summary.
fn update(words: &str, of: &str) -> Vec<Value> {
    let row = |text: &str| {
        json!({"type": "assistant", "timestamp": "2026-01-02T10:04:00Z", "thinkingDisplay": "updates",
               "message": {"id": of, "stop_reason": "tool_use", "content": [
                   {"type": "thinking", "thinking": text, "signature": "x"}]}})
    };
    vec![row(""), row(&format!("{words}\n\n"))]
}

fn opens(of: &str) -> Vec<Value> {
    vec![
        json!({"type": "assistant", "message": {"id": of, "stop_reason": "tool_use", "content": [
        {"type": "tool_use", "id": "d1", "name": TOOL, "input": {"questions": []}}]}}),
    ]
}

const LOST: &str =
    "The rye loaf goes to 4.50 and the wheat loaf to 3.20 from Monday, as flour went up. \
    Both drawn price lists are linked here.";
const POINTS: &str =
    "May the rye loaf cost 4.50, as on the price lists linked in the message above?";

#[test]
fn of_a_message_right_before_the_dialog_the_summary_that_is_left_is_with_the_question() {
    let work = working(&notes(15));
    let rows = [
        vec![owner("raise the prices")],
        work,
        update("The timer test fails as it should.", "m8"),
        works().to_vec(),
        update(LOST, "m9"),
        opens("m9"),
    ]
    .concat();
    let left = format!(
        "Only this summary of its message is left. The whole text and its links were not kept.\n\n{LOST}"
    );
    for ask in [POINTS, ASK_PRICES, "Is the tone right?"] {
        assert_eq!(message(&rows, ask), left, "{ask}");
    }
    let other = "Shall the shop close on Sunday in summer, when most people who buy from us are away at the lake?";
    assert_eq!(message(&rows, other), "");
}

#[test]
fn a_whole_message_goes_before_a_summary_and_is_chosen_as_without_one() {
    let before = [vec![owner("raise the prices"), says(PRICES)]];
    let plain = [before.concat(), opens("m9")].concat();
    let noted = update("I ask about bread, rye, flour and Monday now.", "m9");
    let also = [before.concat(), noted, opens("m9")].concat();
    // The first is just close enough for the last message before a dialog, and only for that.
    let near = "May bread cost more from Monday on, as flour went up, and shall I tell people who order by \
        phone or by mail today?";
    for ask in [near, ASK_PRICES, "Is it right?"] {
        assert_eq!(message(&plain, ask), PRICES, "{ask}");
        assert_eq!(message(&also, ask), PRICES, "{ask}");
    }
}

#[test]
fn thinking_and_a_note_before_another_tool_are_not_the_message_before_the_dialog() {
    let mut reasoned = update(LOST, "m9");
    reasoned[1]["thinkingDisplay"] = json!("summarized");
    let noted = [update(LOST, "m8"), works().to_vec()].concat();
    // Two tools in one message, and the note is for the first.
    let mut beside = update(LOST, "m9");
    beside.push(works()[0].clone());
    beside[2]["message"]["id"] = json!("m9");
    for before in [reasoned, noted, beside] {
        let rows = [vec![owner("go")], before, opens("m9")].concat();
        assert_eq!(message(&rows, POINTS), "");
    }
}

#[test]
fn a_credential_in_a_summary_is_hidden() {
    let key = format!("sk-ant-api03-{}", "a1B2".repeat(12));
    let rows = [
        vec![owner("go")],
        update(&format!("The key of the shop is {key} now."), "m9"),
        opens("m9"),
    ]
    .concat();
    let said = message(&rows, "Is the tone right?");
    assert!(
        said.contains("The key of the shop") && !said.contains(&key),
        "{said}"
    );
}

fn uses(tool: &str, input: Value) -> Vec<Value> {
    vec![
        json!({"type": "assistant", "timestamp": "2026-01-02T10:02:00Z", "cwd": "/w/shop",
        "message": {"content": [{"type": "tool_use", "id": "t", "name": tool, "input": input}]}}),
    ]
}

fn runs(command: &str) -> Vec<Value> {
    uses("Bash", json!({ "command": command }))
}

/// What is shown with `ask` after `rows`, by its file and where it is from.
fn shown_with(rows: &[Value], ask: &str) -> Vec<(String, String)> {
    let all = of(rows, &[ask]).into_iter().next().unwrap_or_default();
    let name = |t: &str| t.rsplit('/').next().unwrap_or_default().to_owned();
    all.shown
        .iter()
        .map(|s| (name(&s.target), s.from.clone()))
        .collect()
}

const LOOK_ASKED: &str = "Which of the two price lists looks better to you?";

#[test]
fn where_no_picture_is_linked_those_it_made_or_looked_at_are_there() {
    let drew = [
        vec![owner("draw the price list")],
        runs("node draw.js --out=old/before.png"),
        vec![owner("again, bigger")],
        runs("node draw.js --out=shots/a.png && cp /tmp/x.png shots/b.png"),
        uses("Read", json!({"file_path": "/w/shop/shots/c.png"})),
        uses("Read", json!({"file_path": "/w/shop/src/draw.js"})),
        uses(
            "Write",
            json!({"file_path": "/w/shop/notes.md", "content": "x"}),
        ),
    ]
    .concat();
    let made = |all: &[(&str, &str)]| -> Vec<(String, String)> {
        all.iter()
            .map(|(n, f)| (n.to_string(), f.to_string()))
            .collect()
    };
    let want = made(&[("a.png", "made"), ("b.png", "made"), ("c.png", "seen")]);
    // Its message with the links is lost, and so is every word of it but a summary.
    let lost = [drew.clone(), update(LOST, "m9"), opens("m9")].concat();
    assert_eq!(shown_with(&lost, LOOK_ASKED), want);
    assert_eq!(shown_with(&lost, POINTS), want);
    // No summary either.
    let none = [drew.clone(), opens("m9")].concat();
    assert_eq!(shown_with(&none, LOOK_ASKED), want);
    // It is about no look and points at nothing.
    let other = "Shall the shop close on Sunday in summer, when most people who buy from us are away at the lake?";
    assert_eq!(shown_with(&lost, other), []);
    // A picture that it linked goes before all of them.
    let linked = [
        drew,
        vec![says("[Both](/w/shop/shots/both.png)")],
        works().to_vec(),
        opens("m9"),
    ]
    .concat();
    assert_eq!(after_looking(&linked, LOOK_ASKED, &[]), ["both.png"]);
}

#[test]
fn a_heap_of_pictures_is_not_offered() {
    let mut rows = vec![owner("fetch the photos")];
    rows.extend(runs("curl -o shots/web.png https://example.com/1.png; wget -O shots/w.png https://example.com/2.png"));
    for n in 0..40 {
        rows.extend(runs(&format!("convert photo.png --out=heap/{n}.png")));
    }
    rows.extend(uses("Read", json!({"file_path": "/w/shop/heap/7.png"})));
    rows.extend(runs("node draw.js --out=shots/a.png"));
    rows.extend(opens("m9"));
    let want = [("7.png", "seen"), ("a.png", "made")].map(|(n, f)| (n.to_owned(), f.to_owned()));
    assert_eq!(shown_with(&rows, LOOK_ASKED), want);
}

#[test]
fn a_dialog_that_is_not_written_yet_has_the_summary_too() {
    let rows = [vec![owner("go")], update(LOST, "m9")].concat();
    assert!(message(&rows, POINTS).ends_with(LOST));
    let worked = [vec![owner("go")], update(LOST, "m9"), works().to_vec()].concat();
    assert_eq!(message(&worked, POINTS), "");
}

#[test]
fn a_question_that_points_above_has_the_lost_message_beside_an_older_one() {
    let rows = [
        vec![owner("raise the prices"), says(PRICES)],
        works().to_vec(),
        update(LOST, "m9"),
        opens("m9"),
    ]
    .concat();
    let said = message(&rows, &format!("As in my message above: {ASK_PRICES}"));
    assert!(
        said.starts_with(PRICES) && said.contains(ONLY_A_SUMMARY) && said.ends_with(LOST),
        "{said}"
    );
    assert_eq!(message(&rows, ASK_PRICES), PRICES);
}

/// What is said about the pictures once it is known which of them open.
#[test]
fn its_owner_is_told_which_pictures_are_guessed_or_missing() {
    let of = |said: &str, shown: &[(&str, &str, bool)]| {
        let one = |(target, from, opens): &(&str, &str, bool)| Shown {
            target: (*target).into(),
            from: (*from).into(),
            had: true,
            wont: (!opens).then(|| "gone".into()),
            ..Shown::default()
        };
        let mut b = Belongs {
            said: said.into(),
            at: None,
            shown: shown.iter().map(one).collect(),
        };
        looked_at(
            &mut b,
            &question("Which of new.png and old.png looks better?"),
            true,
        );
        let left = b.shown.iter().map(|s| s.target.clone()).collect::<Vec<_>>();
        (b.said, left.join(" "))
    };
    let is = |said: &str, left: &str| (said.to_owned(), left.to_owned());
    let lost = format!("{ONLY_A_SUMMARY}\n\n{LOST}");
    let noted = |note: &str| format!("{note}\n\n{ONLY_A_SUMMARY}\n\n{LOST}");
    // Linked, and there: nothing to say. One it names that is gone stays, any other goes.
    let all = [
        ("/w/new.png", "message", true),
        ("/w/old.png", "dialog", false),
        ("/w/other.png", "message", false),
        ("/w/notes.md", "message", false),
    ];
    assert_eq!(of("Both", &all), is("Both", "/w/new.png /w/old.png"));
    assert_eq!(of("", &all[..1]), is("", "/w/new.png"));
    // Not linked.
    let drew = [("/w/a.png", "made", true), ("/w/b.png", "seen", false)];
    assert_eq!(of("", &drew), is(NOT_LINKED, "/w/a.png"));
    assert_eq!(of(&lost, &drew), is(&noted(NOT_LINKED), "/w/a.png"));
    // None at all.
    assert_eq!(of(&lost, &drew[1..]), is(&noted(NO_PICTURE), ""));
    // Something to look at is linked, if no picture.
    let page = [("/w/mock.html", "message", true)];
    assert_eq!(of(&lost, &page), is(&lost, "/w/mock.html"));
    assert_eq!(of("", &[]), is("", ""));
}

fn gone(names: &[&str], b: &mut Belongs) {
    for s in &mut b.shown {
        if names.iter().any(|n| s.target.ends_with(n)) {
            s.wont = Some("gone".into());
        }
    }
}

/// All that `ask` shows after `rows`, once it is known that the files `lost` are not there.
fn after_looking(rows: &[Value], ask: &str, lost: &[&str]) -> Vec<String> {
    let mut b = of(rows, &[ask]).into_iter().next().unwrap_or_default();
    gone(lost, &mut b);
    looked_at(&mut b, &question(ask), true);
    let name = |t: &str| t.rsplit('/').next().unwrap_or_default().to_owned();
    b.shown.iter().map(|s| name(&s.target)).collect()
}

/// A linked picture goes before those the session drew; where none of the linked ones is left, those stand in.
#[test]
fn those_it_drew_stand_in_where_every_linked_picture_is_gone() {
    let rows = [
        vec![owner("draw the price list")],
        runs("node draw.js --out=shots/a.png"),
        vec![says("[Both](/w/shop/shots/both.png)")],
        works().to_vec(),
        opens("m9"),
    ]
    .concat();
    assert_eq!(after_looking(&rows, LOOK_ASKED, &[]), ["both.png"]);
    assert_eq!(after_looking(&rows, LOOK_ASKED, &["both.png"]), ["a.png"]);
    // One that the question itself links stays beside them, as missing.
    let linked = "Is [this](/w/shop/shots/both.png) the right look?";
    assert_eq!(
        after_looking(&rows, linked, &["both.png"]),
        ["both.png", "a.png"]
    );
    assert_eq!(
        after_looking(&rows, linked, &["both.png", "a.png"]),
        ["both.png"]
    );
}

/// A picture that is still to be made is none that is missing.
#[test]
fn a_named_picture_is_missing_only_where_there_was_one() {
    let save = "Shall I save the new logo as docs/logo.png?";
    let first = vec![owner("a logo"), says("I start on it.")];
    let rows = [first.clone(), opens("m9")].concat();
    assert_eq!(after_looking(&rows, save, &["logo.png"]), [""; 0]);
    assert_eq!(after_looking(&rows, save, &[]), ["logo.png"]);
    // It linked it, or it drew it: there was one.
    let linked = "Is [this one](/w/shop/docs/logo.png) the logo?";
    assert_eq!(after_looking(&rows, linked, &["logo.png"]), ["logo.png"]);
    let rows = [first, runs("node draw.js --out=docs/logo.png"), opens("m9")].concat();
    assert_eq!(
        after_looking(&rows, "Is docs/logo.png the logo?", &["logo.png"]),
        ["logo.png"]
    );
}

/// The note on the pictures stands first, where no view folds it away.
#[test]
fn the_note_on_the_pictures_stands_first() {
    let mut b = Belongs {
        said: PRICES.into(),
        at: None,
        shown: vec![Shown {
            target: "/w/a.png".into(),
            from: "made".into(),
            ..Shown::default()
        }],
    };
    looked_at(&mut b, &question(ASK_PRICES), true);
    assert_eq!(b.said, format!("{NOT_LINKED}\n\n{PRICES}"));
    assert_eq!(without_note(&b.said), PRICES);
    assert_eq!(without_note(PRICES), PRICES);
}

/// Nobody looked: that none was found is not said.
#[test]
fn where_nobody_looked_none_is_not_called_missing() {
    let lost = format!("{ONLY_A_SUMMARY}\n\n{LOST}");
    let mut b = Belongs {
        said: lost.clone(),
        at: None,
        shown: Vec::new(),
    };
    looked_at(&mut b, &question(LOOK_ASKED), false);
    assert_eq!(b.said, lost);
}
