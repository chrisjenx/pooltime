//! A job for the owner: its steps on the page, the passage they stand in on the card, and what is
//! not here said on both.

use super::dialog::{page_of, page_with, row, samples, sent, sized};
use super::*;

const SIZES: [(u16, u16); 2] = [(120, 40), (80, 24)];
const ISSUE: &str = "https://github.com/acme/shop-app/issues/52";

/// Item `id` of the jobs whose steps are not all known.
fn more(id: i64) -> Value {
    samples("more_jobs", &[id]).remove(0)
}

/// Item 15 with `n` steps, `above` lines before them and one after.
fn long(n: usize, above: usize) -> Value {
    let mut v = more(15);
    let steps = (1..=n).map(|n| {
        json!({"do": format!("Box {n}: On"), "value": "On", "from": "issue #52", "link": ISSUE})
    });
    v["brief"]["todo"] = steps.collect();
    let line = |n: usize, text: String| json!({"n": n, "text": text});
    let mut lines: Vec<Value> = (1..=above)
        .map(|k| line(k, format!("Before {k}.")))
        .collect();
    let mut head = line(above + 1, "| Box | State |".into());
    head["over"] = json!(true);
    lines.push(head);
    for k in 0..n {
        let mut l = line(above + 2 + k, format!("| Box {} | On |", k + 1));
        l["step"] = json!(k);
        lines.push(l);
    }
    lines.push(line(above + 2 + n, "Leave the **rest**.".into()));
    v["brief"]["passages"] =
        json!([{"from": "issue #52", "link": ISSUE, "of": above + 2 + n, "lines": lines}]);
    v
}

fn on(v: Value, (w, h): (u16, u16)) -> App {
    let mut a = page_of(vec![v]);
    sized(&mut a, w, h);
    a
}

/// The same with its card open.
fn card(v: Value, size: (u16, u16)) -> App {
    let mut a = on(v, size);
    for _ in 0..3 {
        if !a.assistant.card_open() {
            press(&mut a, KeyCode::Right);
        }
    }
    assert!(a.assistant.card_open());
    a
}

/// The text the screen has links on, with their rows.
fn links(a: &App, (w, h): (u16, u16)) -> Vec<(usize, String)> {
    let area = ratatui::layout::Rect::new(0, 0, w, h);
    let hit = crate::fleet::view::ui::hit(a, area, Instant::now(), NOW);
    let all = hit.links.iter();
    all.map(|l| (usize::from(l.y), l.text.clone())).collect()
}

/// The steps stand out, lined up, under what leads them in; what is around them and where else to
/// look is under them.
#[test]
fn the_page_has_the_steps_and_says_what_is_around_them() {
    let when =
        crate::fleet::view::assistant::clock(more(15)["brief"]["also"][1]["at"].as_u64().unwrap());
    for size in SIZES {
        let a = on(more(15), size);
        let lines = lines_of(&a, size.0, size.1);
        let at = row_with(&lines, "  Field             Answer");
        let want = [
            "▸ Email address     Collected · account management",
            "▸ Name              Collected · account management",
            "▸ Delivery address  Collected · app functionality",
            "  Photos            asked the lawyer",
        ];
        for (n, w) in want.iter().enumerate() {
            assert!(lines[at + 1 + n].contains(w), "{w}: {lines:?}");
        }
        let text = lines.join("\n");
        assert!(
            text.contains(&format!("an earlier message, {when}")),
            "{text}"
        );
        // On a tab of its own the question is before the card, and this stays with the keys.
        let more = match size == SIZES[0] {
            true => "→ 7 of 23 lines as written · Also see: #57 (not looked at)",
            false => "               7 of 23 lines are on the card · Also see: #57 (not looked at)",
        };
        let more = row_with(&lines, more);
        assert!(more == at + 5 || size != SIZES[0], "{lines:?}");
        assert!(links(&a, size).contains(&(more, "#57".into())));
        assert!(!text.contains("▸ Photos"), "no step: {text}");
        assert!(text.contains("4 named in its other messages"), "{text}");
        assert!(!text.contains('|'), "{text}");
    }
    // Nothing around them, and nowhere else: nothing is said.
    let mut v = more(15);
    v["brief"]["passages"] = json!([]);
    v["brief"]["also"] = json!([]);
    let text = screen(&on(v, SIZES[0]), 120, 40);
    assert!(
        !text.contains("as written") && !text.contains("Also see"),
        "{text}"
    );
}

/// The card has the whole passage in its order, only the steps marked, and says what is left out.
#[test]
fn the_card_has_the_passage_as_written() {
    let a = card(more(15), (120, 40));
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "  The data form");
    let want = [
        "    Field             Answer",
        "  ▸ Email address     Collected · account management",
        "  ▸ Name              Collected · account management",
        "  ▸ Delivery address  Collected · app functionality",
        "    Photos            asked the lawyer",
        "    … 2 lines left out here",
        "    Skip the photos until I say so.",
        "    +14 lines around this, not shown",
        "    Also see: #57 (not looked at)",
    ];
    for (n, w) in want.iter().enumerate() {
        assert!(lines[at + 1 + n].contains(w), "{w}: {lines:?}");
    }
    // Told apart by more than the mark: the rest is dimmed.
    let mut term = Terminal::new(TestBackend::new(120, 40)).unwrap();
    term.draw(|f| drop(render(f, &a, Instant::now(), NOW)))
        .unwrap();
    let buf = term.backend().buffer();
    let color = |row: usize, text: &str| {
        let x = lines[row]
            .find(text)
            .map(|b| lines[row][..b].chars().count());
        buf[(x.unwrap() as u16, row as u16)].fg
    };
    assert_ne!(color(at + 2, "Email"), color(at + 5, "Photos"));
}

/// Its markdown is read, but for a line of code.
#[test]
fn a_passage_shows_no_markdown() {
    let mut v = more(15);
    let l = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
    l[0]["text"] = json!("### Under **Policy**:");
    l[5] = json!({"n": 6, "text": "- Run `a**b` in **bold**, see [the list](https://x.example/l)"});
    l[6] = json!({"n": 9, "text": "## a **b** `c`", "code": true});
    let text = screen(&card(v.clone(), (120, 40)), 120, 40);
    assert!(text.contains("  Under Policy:"), "{text}");
    assert!(text.contains("- Run a**b in bold, see the list"), "{text}");
    assert!(text.contains("## a **b** `c`"), "{text}");
    // The same of a step and what leads it in, on the page.
    v["brief"]["passages"][0]["lines"][1]["text"] = json!("Set **these** in `Data safety`:");
    v["brief"]["todo"][0] = json!({"do": "Press Save in `# Policy`", "from": "message"});
    let text = screen(&on(v, (120, 40)), 120, 40);
    assert!(text.contains("  Set these in Data safety:"), "{text}");
    assert!(text.contains("▸ Press Save in `# Policy`"), "{text}");
}

/// The line right after the last step is on the page too, dimmed and with no mark: it may turn the
/// steps around.
#[test]
fn the_line_after_the_last_step_is_on_the_page() {
    let mut v = more(15);
    let l = &mut v["brief"]["passages"][0]["lines"][5];
    l["text"] = json!("- Or rather, **don't**.");
    for size in SIZES {
        let lines = lines_of(&on(v.clone(), size), size.0, size.1);
        let at = row_with(&lines, "▸ Delivery address");
        assert!(
            lines[at + 1].contains("                 Or rather, don't."),
            "{lines:?}"
        );
    }
}

/// What it asks stays above its job, from its start; the table's head goes first, then the last steps.
#[test]
fn what_it_asks_stays_above_the_job() {
    let asks = "It asks    I can't sign in to the store console, so this";
    let mut full = page_of(samples("needs_you", &[6, 4, 3]));
    sized(&mut full, 120, 40);
    let mut small = page_of(samples("needs_you", &[6, 4, 3]));
    sized(&mut small, 80, 24);
    for (a, (w, h), more) in [
        (&full, SIZES[0], "→ all"),
        (&small, SIZES[1], "all on the card"),
    ] {
        let lines = lines_of(a, w, h);
        let at = row_with(&lines, asks);
        assert!(lines[at].trim_end().contains(more), "{}", lines[at]);
        let text = lines.join("\n");
        assert!(!text.contains("Field  "), "{text}");
        assert!(text.contains("▸ Location "), "{text}");
    }
    for steps in [10, 24] {
        let text = screen(&on(long(steps, 2), SIZES[1]), 80, 24);
        assert!(text.contains(asks) && text.contains("▸ Box 3 "), "{text}");
        assert!(text.contains(" more steps"), "{text}");
        assert!(text.contains("lines are on the card"), "{text}");
    }
    // Too small for it beside three steps.
    let text = screen(&on(long(24, 2), (80, 21)), 80, 21);
    assert!(
        !text.contains("It asks") && text.contains("▸ Box 3 "),
        "{text}"
    );
    // With room the head is there.
    row(&on(more(15), SIZES[0]), "  Field             Answer");
}

/// A step that is not settled says so on the card too, beside the words as written.
#[test]
fn the_card_says_what_is_not_settled() {
    let mut v = more(15);
    v["brief"]["todo"][1]["open"] = json!(true);
    let todo = v["brief"]["todo"].as_array_mut().unwrap();
    todo.push(json!({"do": "Photos", "open": true, "from": "issue #52", "link": ISSUE}));
    v["brief"]["passages"][0]["lines"][6]["step"] = json!(3);
    for size in SIZES {
        let a = card(v.clone(), size);
        let mut term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        term.draw(|f| drop(render(f, &a, Instant::now(), NOW)))
            .unwrap();
        let lines = lines_of(&a, size.0, size.1);
        for said in [
            "▸ Name              not settled · Collected · account management",
            "▸ not settled · Skip the photos until I say so.",
        ] {
            let y = row_with(&lines, said);
            let x = lines[y][..lines[y].find("not settled").unwrap()]
                .chars()
                .count();
            let cell = &term.backend().buffer()[(x as u16, y as u16)];
            assert!(
                cell.modifier.contains(ratatui::style::Modifier::BOLD),
                "{said}"
            );
        }
        assert_eq!(
            lines.join("\n").matches("not settled").count(),
            2,
            "{lines:?}"
        );
    }
}

/// What stands further from the steps is counted: it may be about them.
#[test]
fn lines_outside_the_passage_are_counted() {
    let mut v = more(15);
    let p = &mut v["brief"]["passages"][0];
    p["lines"]
        .as_array_mut()
        .unwrap()
        .retain(|l| l["n"].as_u64().unwrap() > 1 && l["n"].as_u64().unwrap() < 7);
    p["of"] = json!(5);
    for (n, l) in p["lines"].as_array_mut().unwrap().iter_mut().enumerate() {
        l["n"] = json!(n + 1);
    }
    p["rest"] = json!(2);
    row(&on(v.clone(), SIZES[0]), "→ 5 of 7 lines as written");
    row(
        &card(v.clone(), SIZES[0]),
        "+2 lines around this, not shown",
    );
    v["brief"]["passages"][0]["rest"] = json!(0);
    assert!(!screen(&on(v, SIZES[0]), 120, 40).contains("as written"));
}

/// Steps that the list has no room for are marked on the card, and counted with the rest on the page.
#[test]
fn steps_over_the_most_are_told() {
    let mut v = long(4, 0);
    let l = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
    for n in [3, 4] {
        l[n].as_object_mut().unwrap().remove("step");
        l[n]["extra"] = json!(true);
    }
    l[5]["after"] = json!(true);
    v["brief"]["todo"].as_array_mut().unwrap().truncate(2);
    let text = screen(&on(v.clone(), SIZES[0]), 120, 40);
    assert!(text.contains("+2 more steps on the card"), "{text}");
    assert!(
        !text.contains("Leave the rest"),
        "it is after the last of them: {text}"
    );
    let text = screen(&card(v.clone(), SIZES[0]), 120, 40);
    assert!(
        text.contains("▸ Box 4  On") && text.contains("  Leave the rest"),
        "{text}"
    );
    // On a cut list they are among those that are left.
    let mut many = long(24, 0);
    many["brief"]["passages"][0]["lines"]
        .as_array_mut()
        .unwrap()
        .push(json!({"n": 27, "text": "| Box 25 | On |", "extra": true}));
    let text = screen(&on(many, SIZES[1]), 80, 24);
    let shown = (1..25)
        .filter(|n| text.contains(&format!("▸ Box {n} ")))
        .count();
    assert!(
        text.contains(&format!("↓ {} more steps", 25 - shown)),
        "{text}"
    );
    // Another one is another job.
    let mut a = on(v.clone(), SIZES[0]);
    ch(&mut a, '1');
    v["brief"]["passages"][0]["lines"][4]["text"] = json!("| Box 4 | Off |");
    load(&mut a, overview(vec![v], vec![], vec![]), vec![]);
    later(&mut a, KeyCode::Enter);
    assert!(a.assistant.held_text().is_none());
}

/// Which message the steps are from is said, and that one of them has no line here.
#[test]
fn another_message_is_named_with_its_time() {
    let mut v = more(15);
    let at = NOW - 40 * 60_000;
    for s in v["brief"]["todo"].as_array_mut().unwrap() {
        s["from"] = json!("an earlier message");
        s.as_object_mut().unwrap().remove("link");
    }
    let p = &mut v["brief"]["passages"][0];
    p["from"] = json!("an earlier message");
    p["at"] = json!(at);
    p.as_object_mut().unwrap().remove("link");
    let said = format!(
        "an earlier message, {}",
        crate::fleet::view::assistant::clock(at)
    );
    row(&on(v.clone(), SIZES[0]), &format!(", from {said}"));
    let none = json!({"from": "a later message", "at": at + 60_000, "of": 7});
    v["brief"]["passages"].as_array_mut().unwrap().push(none);
    row(&on(v.clone(), SIZES[0]), "→ 7 of 30 lines as written");
    let mut a = card(v, SIZES[0]);
    let mut text = screen(&a, 120, 40);
    press(&mut a, KeyCode::PageUp);
    text += &screen(&a, 120, 40);
    assert!(text.contains(&format!("             {said}")), "{text}");
    let later = text
        .lines()
        .position(|l| l.contains("  a later message, "))
        .unwrap();
    assert!(
        text.lines()
            .nth(later + 1)
            .unwrap()
            .contains("… 7 lines left out here"),
        "{text}"
    );
}

/// A value is never changed by reading its markdown.
#[test]
fn a_value_stays_as_it_is_written() {
    let values = [
        "*.example.com",
        "dist/*.js",
        "__init__",
        "list[0] to 5*3",
        "**/build/**",
    ];
    let mut v = more(15);
    let step = |(n, w): (usize, &&str)| json!({"do": format!("Box {n}: {w}"), "value": w, "from": "message"});
    v["brief"]["todo"] = values.iter().enumerate().map(step).collect();
    let line = |(n, w): (usize, &&str)| json!({"n": n + 1, "text": format!("| Box {n} | {w} |"), "step": n});
    let mut lines: Vec<Value> = values.iter().enumerate().map(line).collect();
    lines.push(json!({"n": 6, "text": "Not *.test.example, nor `a_*_b`.", "after": true}));
    v["brief"]["passages"] = json!([{"from": "message", "of": 6, "lines": lines}]);
    v["asked"]["text"] = json!("*.example.com stays, and dist/*.js too.");
    for a in [on(v.clone(), SIZES[0]), card(v, SIZES[0])] {
        let text = screen(&a, 120, 40);
        for (n, w) in values.iter().enumerate() {
            assert!(text.contains(&format!("▸ Box {n}  {w}")), "{w}: {text}");
        }
        assert!(text.contains("  Not *.test.example, nor a_*_b."), "{text}");
        assert!(
            text.contains("*.example.com stays, and dist/*.js too."),
            "{text}"
        );
    }
}

/// What a step sets comes read already: marks that are left are its own.
#[test]
fn a_value_keeps_the_marks_it_has() {
    let mut v = more(15);
    v["brief"]["todo"] = json!([{"do": "Title: `a` or `b`", "value": "`a` or `b`", "from": "message"},
        {"do": "Channel: # shop", "value": "# shop", "from": "message"},
        {"do": "Write **now** there", "from": "message"}]);
    let text = screen(&on(v, SIZES[0]), 120, 40);
    for want in [
        "▸ Title    `a` or `b`",
        "▸ Channel  # shop",
        "▸ Write **now** there",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
}

/// Only a step has its mark, whatever a source writes; code keeps its indent.
#[test]
fn no_other_line_looks_like_a_step() {
    let mut v = more(15);
    let l = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
    l[1]["text"] = json!("▸ Set these:");
    l[5]["text"] = json!("| ▸ Photos | asked the lawyer |");
    l[6] = json!({"n": 9, "text": "  indented();", "code": true});
    let page = screen(&on(v.clone(), SIZES[0]), 120, 40);
    let card = screen(&card(v, SIZES[0]), 120, 40);
    for text in [&page, &card] {
        assert_eq!(text.matches('▸').count(), 3, "{text}");
        assert!(
            text.contains("  Set these:") && text.contains("Photos"),
            "{text}"
        );
    }
    assert!(card.contains("                 indented();"), "{card}");
}

/// More places than there is room for are counted, each with what it stands for.
#[test]
fn places_that_are_not_named_are_counted() {
    let mut v = more(15);
    let mut also: Vec<Value> = (60..65)
        .map(|n| json!({"label": format!("#{n}")}))
        .collect();
    also.push(json!({"label": "7 named in its other messages", "other": true, "more": 7}));
    v["brief"]["also"] = json!(also);
    let text = screen(&on(v.clone(), SIZES[0]), 120, 40);
    assert!(text.contains("#63 · +8"), "{text}");
    let text = screen(&card(v, SIZES[0]), 120, 40);
    assert!(
        text.contains("#64 · 7 named in its other messages"),
        "{text}"
    );
}

/// The sentences of one paragraph run on, but for those that are steps.
#[test]
fn a_paragraph_stays_one() {
    let mut v = more(15);
    v["brief"]["passages"][0]["lines"] = json!([
        {"n": 1, "text": "First this."},
        {"n": 2, "text": "Then that.", "joined": true},
        {"n": 3, "text": "Press Save.", "joined": true, "step": 0},
        {"n": 4, "text": "Not twice.", "joined": true},
    ]);
    v["brief"]["passages"][0]["of"] = json!(4);
    let lines = lines_of(&card(v, (120, 40)), 120, 40);
    let at = row_with(&lines, "    First this. Then that.");
    assert!(lines[at + 1].contains("▸ Press Save."), "{lines:?}");
    assert!(lines[at + 2].contains("  Not twice."), "{lines:?}");
}

/// Without steps it says what it knows: that it found none, and where they may be.
#[test]
fn no_steps_found_says_where_to_look() {
    for size in SIZES {
        for a in [on(more(16), size), card(more(16), size)] {
            let lines = lines_of(&a, size.0, size.1);
            let text = lines.join("\n");
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let want = "I found no steps · Also see: #52 (cut";
            assert!(flat.contains(want), "{text}");
            assert!(
                flat.contains("Your job Update the store's data form"),
                "{text}"
            );
            assert!(flat.contains("couldn't read #57"), "{text}");
            assert!(!text.contains("didn't say"), "{text}");
        }
    }
    // To ask is an option there, and the pick only where there is nowhere else to look.
    let a = on(more(16), SIZES[0]);
    assert!(row(&a, "4. Ask it first").starts_with("4."), "no mark");
    assert!(row(
        &on(samples("needs_you", &[7]).remove(0), SIZES[0]),
        "I'd say"
    )
    .contains("no steps"));
    // The same where the view adds that option.
    for (also, picks) in [(json!([]), true), (json!([{"label": "#57"}]), false)] {
        let mut v = more(16);
        v["brief"]["also"] = also;
        v["brief"]["dialog"][0]["options"]
            .as_array_mut()
            .unwrap()
            .pop();
        let text = screen(&on(v, SIZES[0]), 120, 40);
        assert!(text.contains("4. Ask it for the steps first"), "{text}");
        assert_eq!(text.contains("✦ 4."), picks, "{text}");
        assert!(!text.contains("It asks without"), "{text}");
    }
}

/// Where the screen cuts the list it says how many steps are left; that, and where else to look, stay
/// wherever it is scrolled to, and no step is passed over.
fn a_cut_list_says_how_many_are_left(steps: usize, size: (u16, u16)) {
    for whole in [false, true] {
        let mut a = match whole {
            true => card(long(steps, 0), size),
            false => on(long(steps, 0), size),
        };
        let mut seen = std::collections::BTreeSet::<usize>::new();
        for n in 0..40 {
            let text = screen(&a, size.0, size.1);
            assert!(text.contains("Also see: #57"), "card: {whole}, {n}: {text}");
            let has = (1..=steps).filter(|n| text.contains(&format!("▸ Box {n} ")));
            let has: Vec<usize> = has.collect();
            if let Some(last) = has.last().filter(|l| **l < steps) {
                let s = if steps - last == 1 { "" } else { "s" };
                let want = format!("↓ {} more step{s}", steps - last);
                assert!(text.contains(&want), "card: {whole}, {n}: {want} {text}");
            } else if has.last() == Some(&steps) {
                assert!(!text.contains("more step"), "{text}");
            }
            seen.extend(has);
            press(
                &mut a,
                [KeyCode::Down, KeyCode::PageDown][usize::from(whole)],
            );
        }
        assert_eq!(seen.len(), steps, "card: {whole}: {seen:?}");
    }
}

in_parts!(a_cut_list_says_how_many_are_left:
    of_14(14, (80, 24)), of_24(24, (80, 24)), of_30(30, (120, 40)),
);

/// However small the screen, the card opens on the steps: from what leads them in, with what is
/// above them told.
#[test]
fn a_small_card_opens_on_the_steps() {
    for above in [0, 1, 9, 30] {
        let mut a = card(long(24, above), (80, 24));
        let s = screen(&a, 80, 24);
        assert!(
            s.contains("▸ Box 1 ") && s.contains("▸ Box 5 "),
            "{above}: {s}"
        );
        assert!(s.contains("Box     State"), "{above}: {s}");
        assert!(s.contains("Store data form"), "its title: {s}");
        let up = s.lines().find(|l| l.contains('↑')).unwrap_or_default();
        assert!(up.contains(" lines"), "{above}: {s}");
        // The message is above it.
        for _ in 0..12 {
            press(&mut a, KeyCode::PageUp);
        }
        let s = screen(&a, 80, 24);
        assert!(s.contains("I can't sign in to the store console"), "{s}");
        press(&mut a, KeyCode::PageDown);
        assert_ne!(screen(&a, 80, 24), s);
    }
    // With room for all of it, it starts at its start.
    let s = screen(&card(more(15), (120, 40)), 120, 40);
    assert!(s.contains("I can't sign in") && !s.contains('↑'), "{s}");
}

/// A long job is answered on its card, and where its steps are a tab.
#[test]
fn a_long_job_is_answered_where_it_is_read() {
    let mut a = card(long(24, 3), (80, 24));
    ch(&mut a, '1');
    later(&mut a, KeyCode::Enter);
    if a.assistant.held_text().is_none() {
        later(&mut a, KeyCode::Enter);
    }
    assert_eq!(sent(&mut a)[0].picked, ["Done, the form is updated"]);
}

/// Other steps are another question.
#[test]
fn a_change_to_the_steps_is_looked_at_first() {
    type Change = fn(&mut Value);
    let changes: [(&str, bool, Change); 6] = [
        ("a value", true, |b| {
            b["todo"][1]["value"] = json!("Not collected")
        }),
        ("one less", true, |b| {
            drop(b["todo"].as_array_mut().unwrap().pop())
        }),
        ("what leads them in", true, |b| {
            b["passages"][0]["lines"][1]["text"] = json!("Never do these:");
        }),
        ("the line right after", true, |b| {
            b["passages"][0]["lines"][5]["text"] = json!("| Photos | later |");
        }),
        ("a line around them", false, |b| {
            b["passages"][0]["lines"][6]["text"] = json!("Photos can wait.");
        }),
        ("another place", false, |b| b["also"] = json!([])),
    ];
    for (what, asks, change) in changes {
        let mut a = on(more(15), SIZES[0]);
        ch(&mut a, '1');
        let mut v = more(15);
        change(&mut v["brief"]);
        load(&mut a, overview(vec![v], vec![], vec![]), vec![]);
        later(&mut a, KeyCode::Enter);
        assert_eq!(a.assistant.held_text().is_none(), asks, "{what}");
        if asks {
            later(&mut a, KeyCode::Enter);
            assert!(a.assistant.held_text().is_some(), "{what}");
        }
    }
}

/// A closed job says how many steps it has, or that none were found.
#[test]
fn a_closed_job_says_what_it_has() {
    for (v, want) in [
        (more(15), "3 values"),
        (more(16), "no steps found"),
        (samples("needs_you", &[7]).remove(0), "no steps found"),
        (
            samples("needs_you", &[6]).remove(0),
            "10 values, 1 not settled",
        ),
    ] {
        let mut a = page_with(samples("needs_you", &[4]), vec![v], vec![]);
        sized(&mut a, 120, 40);
        for _ in 0..12 {
            if screen(&a, 120, 40).contains("❯ Your jobs") {
                break;
            }
            press(&mut a, KeyCode::Down);
        }
        press(&mut a, KeyCode::Right);
        let line = row(&a, "Store data form  ");
        assert!(line.contains(&format!("a job for you · {want} ")), "{line}");
    }
}

/// A job whose steps are in the message that asks: a table of `n` in it, after `above` lines, as the
/// server sends them.
fn in_its_message(n: usize, above: usize) -> Value {
    let mut v = more(15);
    let mut text: Vec<String> = (1..=above).map(|k| format!("Line {k} before.\n")).collect();
    text.push("The store asks for **these**:\n".into());
    let head = ["| Field | Answer |".to_owned(), "|---|---|".to_owned()];
    let steps = (1..=n).map(|k| format!("| Box {k} | `State {k}` |"));
    let table: Vec<String> = head.into_iter().chain(steps).collect();
    text.push(table.join("\n"));
    text.push("\nNothing else on that page changes.\n\nTell me when it is saved.".into());
    let mut lines = vec![json!({"n": 1, "text": "The store asks for **these**:", "over": true})];
    lines.push(json!({"n": 2, "text": table[0], "over": true}));
    for k in 0..n {
        lines.push(json!({"n": k + 3, "text": table[k + 2], "step": k}));
    }
    v["asked"] =
        json!({"at": NOW - 60_000, "text": text.join("\n"), "quote": "Tell me when it is saved."});
    let step = |k| json!({"do": format!("Box {k}: State {k}"), "value": format!("State {k}"), "from": "message"});
    v["brief"]["todo"] = (1..=n).map(step).collect();
    v["brief"]["also"] = json!([]);
    v["brief"]["passages"] =
        json!([{"from": "message", "of": n + 2, "lines": lines, "rest": above + 2}]);
    v
}

/// The card has such a passage once, where it stands in the message, with the steps marked there.
#[test]
fn steps_in_the_message_are_marked_there() {
    let a = card(in_its_message(3, 1), (120, 40));
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "The store asks for these:");
    let want = [
        "Field  Answer",
        "▸ Box 1  State 1",
        "▸ Box 2  State 2",
        "▸ Box 3  State 3",
        "",
        "Nothing else on that page changes.",
        "",
        "Tell me when it is saved.",
    ];
    let got: Vec<&str> = (lines[at + 1..].iter().take(want.len()))
        .map(|l| l.trim())
        .collect();
    assert_eq!(got, want, "{lines:#?}");
    assert!(lines[..at].iter().any(|l| l.contains("Line 1 before.")));
    let text = lines.join("\n");
    for once in ["Box 1", "Field  Answer", "The store asks for these:"] {
        assert_eq!(text.matches(once).count(), 1, "{once}: {text}");
    }
    assert!(text.contains(", as marked above"), "{text}");
    assert!(!text.contains('|') && !text.contains('`'), "{text}");
    assert!(!text.contains("not shown"), "all of it is here: {text}");
    // A line that the passage leaves out has its place in the message.
    let mut v = in_its_message(3, 1);
    let l = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
    l.remove(3);
    let lines = lines_of(&card(v.clone(), (120, 40)), 120, 40);
    let at = row_with(&lines, "▸ Box 1  State 1");
    assert_eq!(lines[at + 1].trim(), "Box 2  State 2", "{lines:#?}");
    // One that it doesn't know of makes it another passage.
    v["brief"]["passages"][0]["lines"][3]["n"] = json!(4);
    let text = screen(&card(v, (120, 40)), 120, 40);
    assert_eq!(
        text.matches("The store asks for these:").count(),
        2,
        "{text}"
    );
    // Where it is not found as it was read, it has its own place.
    let mut v = in_its_message(3, 1);
    v["asked"]["text"] = json!("I can't do this one.\n\nTell me when it is saved.");
    let text = screen(&card(v, (120, 40)), 120, 40);
    assert!(text.contains("▸ Box 2  State 2"), "{text}");
    assert!(!text.contains("as marked above"), "{text}");
}

/// A small card opens on the steps in the message, too.
#[test]
fn a_small_card_opens_on_the_steps_in_the_message() {
    for above in [1, 9, 30] {
        let s = screen(&card(in_its_message(24, above), (80, 24)), 80, 24);
        assert!(
            s.contains("▸ Box 1 ") && s.contains("Field   Answer"),
            "{above}: {s}"
        );
    }
}

/// The message has one number of lines, wherever it is told: a table's rule is none.
#[test]
fn the_lines_of_a_message_are_counted_one_way() {
    // 1 line, what leads in, the head, 6 steps and 2 more.
    let s = screen(&on(in_its_message(6, 1), SIZES[0]), 120, 40);
    assert!(s.contains("→ all 11 lines"), "{s}");
    assert!(!s.contains(" of 11 lines"), "{s}");
    // The card counts them the same.
    let s = s + &screen(&card(in_its_message(6, 1), SIZES[0]), 120, 40);
    let counts: Vec<&str> = (s.split_whitespace().collect::<Vec<_>>().windows(2))
        .filter(|w| w[1] == "lines")
        .map(|w| w[0])
        .collect();
    assert!(
        !counts.is_empty() && counts.iter().all(|n| *n == "11"),
        "{counts:?}: {s}"
    );
}

/// Any message on the card has its tables in columns.
#[test]
fn a_table_in_a_message_has_columns() {
    let mut v = samples("needs_you", &[4]).remove(0);
    v["asked"]["text"] = json!(
        "Two rules:\n\n| Rule | Now |\n|:--|--:|\n| Under €20 | **off** |\n| Bundles | on |\n\n```\n| a | b |\n```\n\nTurn it off?"
    );
    let lines = lines_of(&card(v, (120, 40)), 120, 40);
    let at = row_with(&lines, "Rule       Now");
    assert_eq!(lines[at + 1].trim_end(), " Under €20  off", "{lines:#?}");
    assert_eq!(lines[at + 2].trim_end(), " Bundles    on");
    row_with(&lines, " | a | b |");
}

/// Item 15 with the steps `Turn on Backups` and `Press Save`, and `between` them.
fn with_between(between: &[&str]) -> Value {
    let mut v = more(15);
    let step = |t: &str| json!({"do": t, "from": "issue #52", "link": ISSUE});
    v["brief"]["todo"] = json!([step("Turn on Backups"), step("Press Save")]);
    let line = |n: usize, text: &str| json!({"n": n, "text": text});
    let mut lines = vec![line(1, "In the console:")];
    lines[0]["over"] = json!(true);
    lines.push(line(2, "- Turn on Backups"));
    lines[1]["step"] = json!(0);
    for (k, t) in between.iter().enumerate() {
        lines.push(line(3 + k, t));
    }
    lines.push(line(3 + between.len(), "- Press Save"));
    let last = lines.len() - 1;
    lines[last]["step"] = json!(1);
    v["brief"]["passages"] =
        json!([{"from": "issue #52", "link": ISSUE, "of": lines.len(), "lines": lines}]);
    v
}

/// What stands between two steps may turn the first around: it is there, or that something is.
#[test]
fn what_is_between_two_steps_is_on_the_page() {
    let never = "only on staging, never on live";
    for size in SIZES {
        let at = |v: Value, k: usize| {
            let lines = lines_of(&on(v, size), size.0, size.1);
            let at = row_with(&lines, "▸ Turn on Backups");
            lines[at + k].trim().to_owned()
        };
        let one = || with_between(&[never]);
        assert_eq!(
            (at(one(), 1), at(one(), 2)),
            (never.into(), "▸ Press Save".into())
        );
        let two = || with_between(&[never, "- and after ten"]);
        assert_eq!(at(two(), 2), "and after ten");
        assert_eq!(at(two(), 3), "▸ Press Save");
        let three = || with_between(&[never, "and after ten", "by hand"]);
        assert_eq!(at(three(), 2), "and after ten");
        assert_eq!(at(three(), 4), "▸ Press Save");
        // Of more those right beside a step.
        let five = || with_between(&[never, "and after ten", "by hand", "alone", "at night"]);
        let rows = |v: Value| (1..=4).map(|k| at(v.clone(), k)).collect::<Vec<_>>();
        let want = [never, "… 3 lines left out here", "at night", "▸ Press Save"];
        assert_eq!(rows(five()), want);
        let cut = |all: &[u64]| {
            let mut v = five();
            let lines = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
            lines.retain(|l| !all.contains(&l["n"].as_u64().unwrap()));
            rows(v)
        };
        let left = |n: u32| format!("… {n} lines left out here");
        assert_eq!(cut(&[3])[..3], [left(4), want[2].into(), want[3].into()]);
        assert_eq!(cut(&[7])[..3], [never.to_owned(), left(4), want[3].into()]);
        assert_eq!(cut(&[3, 7])[..2], [left(5), want[3].into()]);
        // Also of what the server left out.
        let mut left = one();
        let lines = left["brief"]["passages"][0]["lines"]
            .as_array_mut()
            .unwrap();
        lines.remove(2);
        assert_eq!(at(left, 1), "… 1 line left out here");
        assert_eq!(at(with_between(&[]), 1), "▸ Press Save");
    }
}

/// A line without words is no neighbour of a step, takes no row and is not told as left out: what
/// is behind it counts.
#[test]
fn a_line_without_words_is_no_neighbour() {
    let never = "only on staging, never on live";
    let ten = "and after ten";
    for bare in ["<br>", ">", "![](docs/shop.png)"] {
        for size in SIZES {
            for full in [false, true] {
                let rows = |between: &[&str]| -> Vec<String> {
                    let v = with_between(between);
                    let a = if full { card(v, size) } else { on(v, size) };
                    let lines = lines_of(&a, size.0, size.1);
                    let from = row_with(&lines, "Turn on Backups");
                    let end = row_with(&lines, "Press Save");
                    let some = lines[from + 1..end].iter().map(|l| l.trim().to_owned());
                    some.collect()
                };
                let none: [&str; 0] = [];
                assert_eq!(rows(&[bare]), none, "{bare} {full}");
                assert_eq!(rows(&[bare, bare]), none, "{bare} {full}");
                assert_eq!(rows(&[bare, never, bare]), [never], "{bare} {full}");
                assert_eq!(rows(&[never, bare, ten]), [never, ten], "{bare} {full}");
                let three = [never, bare, "by hand", bare, ten];
                assert_eq!(rows(&three), [never, "by hand", ten], "{bare} {full}");
                // What says no more than words do.
                assert_eq!(rows(&["<https://shop.example>"]).len(), 1);
            }
        }
        // What it shows can be opened from the card.
        let v = with_between(&["![the shop today](https://shop.example/a.png)"]);
        assert!(screen(&card(v, SIZES[0]), SIZES[0].0, SIZES[0].1).contains("the shop today"));
        // What leads them in, and what is right before the first or after the last.
        let text =
            format!("Don't do this yet.\n\n{bare}\n\nPress Save.\n\n{bare}\n\nOr rather, don't.");
        let v = from_issue(&text, &["Press Save."], &[]);
        for a in [on(v.clone(), SIZES[0]), card(v, SIZES[0])] {
            let lines = lines_of(&a, SIZES[0].0, SIZES[0].1);
            let at = row_with(&lines, "▸ Press Save");
            assert_eq!(lines[at - 1].trim(), "Don't do this yet.", "{lines:#?}");
            assert_eq!(lines[at + 1].trim(), "Or rather, don't.", "{lines:#?}");
        }
    }
}

/// A job of `steps` with `text` as its passage in an issue, a sentence a line, without the places `cut`: as the
/// server makes it.
fn from_issue(text: &str, steps: &[&str], cut: &[u32]) -> Value {
    use crate::fleet::claude::passage::{grounded, Said};
    use crate::fleet::proto::TodoStep;
    let said = [Said {
        text: text.into(),
        ..Said::default()
    }];
    let step = |q: &&str| TodoStep {
        text: (*q).into(),
        from: "message".into(),
        ..TodoStep::default()
    };
    let steps: Vec<TodoStep> = steps.iter().map(step).collect();
    let of = steps.len();
    let mut got = grounded(steps, &said, &[], Vec::new(), &[]);
    assert_eq!(got.todo.len(), of, "{text}");
    let link = || Some(ISSUE.to_owned());
    for s in &mut got.todo {
        (s.from, s.link) = ("issue #52".into(), link());
    }
    for p in &mut got.passages {
        (p.from, p.link) = ("issue #52".into(), link());
        p.lines.retain(|l| !cut.contains(&l.n));
    }
    let mut v = more(15);
    v["brief"]["todo"] = json!(got.todo);
    v["brief"]["passages"] = json!(got.passages);
    v["brief"]["also"] = json!([]);
    v
}

/// What is right before and right after a step of an issue may turn it around: it is there, dimmed, once.
#[test]
fn what_is_right_beside_a_step_is_on_the_page() {
    let not = "Do not run it inside a container.";
    let run = "Run node --version now.";
    let share = "Set Sharing to Everyone.";
    for (text, step, rows) in [
        (
            format!("Don't do this yet.\n\n{share}"),
            share,
            ["Don't do this yet.", "▸ Set Sharing to Everyone."],
        ),
        (
            format!("{not} {run}"),
            run,
            [not, "▸ Run node --version now."],
        ),
        (
            format!("{run} {not}"),
            run,
            ["▸ Run node --version now.", not],
        ),
        (
            format!("{share} Or rather, don't."),
            share,
            ["▸ Set Sharing to Everyone.", "Or rather, don't."],
        ),
    ] {
        let v = from_issue(&text, &[step], &[]);
        for size in SIZES {
            for a in [on(v.clone(), size), card(v.clone(), size)] {
                let lines = lines_of(&a, size.0, size.1);
                let at = row_with(&lines, rows[0]);
                assert_eq!(lines[at + 1].trim(), rows[1], "{lines:#?}");
                let beside = if rows[0].starts_with('▸') {
                    rows[1]
                } else {
                    rows[0]
                };
                assert_eq!(lines.join("\n").matches(beside).count(), 1, "{lines:#?}");
                let mut term = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
                term.draw(|f| drop(render(f, &a, Instant::now(), NOW)))
                    .unwrap();
                let at = row_with(&lines, beside);
                let x = lines[at].chars().take_while(|c| *c == ' ').count();
                let cell = &term.backend().buffer()[(x as u16, at as u16)];
                assert_eq!(cell.fg, GREY, "{beside}");
            }
        }
        // Where it isn't in the passage its place says so.
        let n = if rows[0].starts_with('▸') { 2 } else { 1 };
        for size in SIZES {
            let v = from_issue(&text, &[step], &[n]);
            for a in [on(v.clone(), size), card(v, size)] {
                let lines = lines_of(&a, size.0, size.1);
                let at = row_with(&lines, "… 1 line left out here");
                let step = row_with(&lines, "▸ ");
                assert_eq!(at + 1, step + usize::from(n == 2) * 2, "{lines:#?}");
            }
        }
    }
}

/// Six steps with a line between any two, cut to what fits: the last one there has what is right beside
/// it, and the others are counted.
fn a_cut_list_keeps_what_is_beside_its_last_step(
    whole: bool,
    heights: std::ops::RangeInclusive<u16>,
) {
    let steps: Vec<String> = (1..=6).map(|n| format!("Set box {n} to on.")).collect();
    let quotes: Vec<&str> = steps.iter().map(String::as_str).collect();
    let mut text = "Don't do this yet.".to_owned();
    for (n, s) in (1..).zip(&steps) {
        text += &format!("\n\n{s}\n\nOnly on day {n}, never before.");
    }
    let v = from_issue(&text, &quotes, &[]);
    let mut least = 6;
    let cuts = heights.contains(&15);
    for h in heights {
        let size = (80, h);
        let mut a = match whole {
            true => card(v.clone(), size),
            false => on(v.clone(), size),
        };
        let mut seen = std::collections::BTreeSet::new();
        for n in 0..14 {
            let lines = lines_of(&a, size.0, size.1);
            let text = lines.join("\n");
            let has = (1..=6).filter(|n| text.contains(&format!("▸ Set box {n} to on.")));
            let has: Vec<usize> = has.collect();
            for k in &has {
                let after = format!("Only on day {k}, never before.");
                assert!(text.contains(&after), "{size:?} card {whole} {n}: {text}");
            }
            if let Some(last) = has.last().filter(|l| **l < 6) {
                let s = if *last == 5 { "" } else { "s" };
                let want = format!("↓ {} more step{s}", 6 - last);
                assert!(text.contains(&want), "{size:?} card {whole} {n}: {text}");
            }
            if n == 0 && !has.is_empty() {
                assert!(text.contains("Don't do this yet."), "{size:?}: {text}");
                least = least.min(has.len());
            }
            seen.extend(has);
            press(&mut a, KeyCode::PageDown);
        }
        assert_eq!(seen.len(), 6, "{size:?} card {whole}: {seen:?}");
    }
    assert!(least < 4 || !cuts, "it was cut");
}

// A lower one has no three rows for the steps.
in_parts!(a_cut_list_keeps_what_is_beside_its_last_step:
    page_from_15(false, 15..=20), page_from_21(false, 21..=26), page_from_27(false, 27..=33),
    page_from_34(false, 34..=40), card_from_15(true, 15..=27), card_from_28(true, 28..=40),
);

/// Among other decisions a cut list goes on with a page, too.
#[test]
fn a_cut_list_goes_on_among_other_decisions() {
    let mut v = from_issue(
        &format!(
            "Don't do any of this before May. Each step is a setting to change in the console:\n\n{}\n\n\
             Tell nobody.",
            (1..=6)
                .map(|n| format!("{n}. Set box {n} to on."))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        &(1..=6)
            .map(|n| format!("Set box {n} to on."))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        &[],
    );
    for s in v["brief"]["todo"].as_array_mut().unwrap() {
        s["open"] = json!(true);
    }
    let mut all = samples("needs_you", &[4, 3, 14]);
    all.insert(1, v);
    let mut a = page_of(all);
    sized(&mut a, 80, 24);
    for _ in 0..20 {
        if a.assistant.card_id() != Some(15) {
            later(&mut a, KeyCode::Down);
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    let id = a.assistant.card_id();
    for _ in 0..6 {
        let text = screen(&a, 80, 24);
        seen.extend((1..=6).filter(|n| text.contains(&format!("▸ Set box {n} "))));
        if seen.len() < 6 {
            later(&mut a, KeyCode::PageDown);
            assert_eq!(a.assistant.card_id(), id, "{text}\n{}", screen(&a, 80, 24));
        }
    }
    assert_eq!(seen.len(), 6, "{}", screen(&a, 80, 24));
}

/// The head of a table gives way only where it names its columns and no more.
#[test]
fn a_head_that_says_not_to_stays() {
    for (head, stays) in [("| Box | State |", false), ("| Do not set | To |", true)] {
        let mut v = long(5, 0);
        v["brief"]["passages"][0]["lines"][0]["text"] = json!(head);
        let mut cut = false;
        for h in 18..=40 {
            let text = screen(&on(v.clone(), (80, h)), 80, h);
            if !text.contains("▸ Box 1 ") {
                continue;
            }
            let there = text.contains(if stays { "Do not set" } else { "State" });
            assert!(there || !stays, "{h}: {text}");
            cut |= !there;
        }
        assert_eq!(cut, !stays, "{head}");
    }
}

/// Whether one more look is asked for when `was` becomes `is`.
fn looks_again(was: Value, is: Value) -> bool {
    use super::gate::{by_hand, draw, keys, refresh, status, went, WIDE};
    let mut a = by_hand(page_of(vec![was]), WIDE);
    keys(&mut a, WIDE, &[KeyCode::Char('1')]);
    refresh(&mut a, vec![is]);
    draw(&a, WIDE);
    keys(&mut a, WIDE, &[KeyCode::Enter]);
    went(&mut a) == 0 && status(&a) == "what it asks changed: look again"
}

/// Anything that says what to do, or where, is looked at again.
#[test]
fn what_says_what_to_do_is_looked_at_again() {
    let was = || {
        let mut v = with_between(&["only on staging, never on live"]);
        let lines = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
        lines.insert(0, json!({"n": 1, "text": "## Staging"}));
        for (n, l) in lines.iter_mut().enumerate() {
            l["n"] = json!(n + 1);
        }
        v
    };
    assert!(!looks_again(was(), was()));
    let changes: [fn(&mut Value); 5] = [
        |v| v["brief"]["passages"][0]["lines"][3]["text"] = json!("on live too"),
        |v| {
            let l = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
            l.remove(3);
        },
        |v| v["brief"]["passages"][0]["lines"][0]["text"] = json!("## Live"),
        |v| v["brief"]["job_where"] = json!({"text": "The live console", "target": ISSUE}),
        |v| v["brief"]["job_what"] = json!("Turn the live backups on."),
    ];
    for (n, change) in changes.iter().enumerate() {
        let mut is = was();
        change(&mut is);
        assert!(looks_again(was(), is), "{n}");
    }
}

/// So is a line right beside a step, before it or after it.
#[test]
fn a_change_beside_a_step_is_looked_at_again() {
    let of = |before: &str, after: &str| {
        let step = "Set Sharing to Everyone.";
        from_issue(&format!("{before}\n\n{step}\n\n{after}"), &[step], &[])
    };
    let was = || of("Do this today.", "That is all.");
    assert!(!looks_again(was(), was()));
    assert!(looks_again(was(), of("Don't do this yet.", "That is all.")));
    assert!(looks_again(
        was(),
        of("Do this today.", "Or rather, don't.")
    ));
    // Also that it isn't there any more.
    let mut is = was();
    let lines = is["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
    lines.remove(0);
    assert!(looks_again(was(), is));
}

/// A step that stands in no passage is on the card, under what is quoted.
#[test]
fn a_step_in_no_passage_is_on_the_card() {
    let mut v = with_between(&[]);
    let alone = json!({"do": "Tell the shop", "from": "issue #52", "link": ISSUE});
    v["brief"]["todo"].as_array_mut().unwrap().push(alone);
    let lines = lines_of(&card(v, SIZES[0]), 120, 40);
    let at = row_with(&lines, "▸ - Press Save");
    assert!(row_with(&lines, "▸ Tell the shop") > at, "{lines:#?}");
    assert_eq!(lines.join("\n").matches("▸ ").count(), 3);
}

/// Only what may be opened is a link.
#[test]
fn an_unsafe_link_opens_nothing() {
    for bad in ["javascript:alert(1)", "file:///etc/passwd"] {
        let mut v = with_between(&[]);
        for s in v["brief"]["todo"].as_array_mut().unwrap() {
            s["link"] = json!(bad);
        }
        v["brief"]["passages"][0]["link"] = json!(bad);
        v["brief"]["job_where"] = json!({"text": "The console", "target": bad});
        v["brief"]["also"] = json!([{"label": "#57", "link": bad}]);
        for a in [on(v.clone(), SIZES[0]), card(v.clone(), SIZES[0])] {
            let area = ratatui::layout::Rect::new(0, 0, 120, 40);
            let hit = crate::fleet::view::ui::hit(&a, area, Instant::now(), NOW);
            let opens = hit.links.iter().any(|l| l.url.contains(bad));
            assert!(!opens, "{bad}");
        }
    }
}

/// Lines left out between two rows of a table are told between them, and its columns hold.
#[test]
fn a_gap_in_a_table_is_told_there() {
    let mut v = long(4, 0);
    let lines = v["brief"]["passages"][0]["lines"].as_array_mut().unwrap();
    for l in lines.iter_mut().skip(3) {
        l["n"] = json!(l["n"].as_u64().unwrap() + 2);
    }
    v["brief"]["passages"][0]["of"] = json!(8);
    let lines = lines_of(&card(v, SIZES[0]), 120, 40);
    let at = row_with(&lines, "▸ Box 2  On");
    assert_eq!(
        lines[at + 1].trim(),
        "… 2 lines left out here",
        "{lines:#?}"
    );
    assert!(lines[at + 2].contains("▸ Box 3  On"), "{lines:#?}");
}

/// Code is read as it was written: with its spaces, and with what looks like a link in it.
#[test]
fn code_keeps_its_characters() {
    let code = "cut  -f1   [a](b)";
    let mut v = with_between(&[]);
    v["asked"]["text"] = json!(format!(
        "Run `{code}` first.\n\n```\n{code}\n    [c](https://x.example/d)\n```\n\nIs it done?"
    ));
    v["brief"]["todo"][0]["do"] = json!(format!("Run `{code}`"));
    v["brief"]["passages"][0]["lines"][1]["text"] = json!(format!("- Run `{code}`"));
    let page = screen(&on(v.clone(), SIZES[0]), 120, 40);
    assert!(page.contains(&format!("▸ Run `{code}`")), "{page}");
    assert!(page.contains(&format!("Run {code} first.")), "{page}");
    let lines = lines_of(&card(v, SIZES[0]), 120, 40);
    let text = lines.join("\n");
    assert_eq!(text.matches(code).count(), 3, "{text}");
    assert!(text.contains("    [c](https://x.example/d)"), "{text}");
}
