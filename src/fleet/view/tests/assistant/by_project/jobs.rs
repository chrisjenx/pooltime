//! A job for the owner whose steps are not all here: a short list never looks like a whole one.

use super::dialog::{page_of, page_with, row, samples, sent, sized};
use super::*;

const SIZES: [(u16, u16); 2] = [(120, 40), (80, 24)];

/// Item `id` of the jobs whose steps are not all known.
fn more(id: i64) -> Value {
    samples("more_jobs", &[id]).remove(0)
}

/// Item 15 with `n` steps.
fn long(n: usize) -> Value {
    let mut v = more(15);
    let steps = (1..=n).map(|n| {
        json!({"do": format!("Box {n}: On"), "value": "On", "from": "issue #52",
            "link": "https://github.com/acme/shop-app/issues/52"})
    });
    v["brief"]["todo"] = steps.collect();
    v
}

fn on(v: Value, (w, h): (u16, u16)) -> App {
    let mut a = page_of(vec![v]);
    sized(&mut a, w, h);
    a
}

/// The text the screen has links on, with where they go.
fn links(a: &App, (w, h): (u16, u16)) -> Vec<(u16, String, String)> {
    let area = ratatui::layout::Rect::new(0, 0, w, h);
    let hit = crate::fleet::view::ui::hit(a, area, Instant::now(), NOW);
    let all = hit.links.iter();
    all.map(|l| (l.y, l.text.clone(), l.url.clone())).collect()
}

/// Under the steps: how many are missing and where they are, with a link.
#[test]
fn what_is_not_among_the_steps_is_said_in_the_dialog() {
    let want = "at least 2 more not shown: issue #52 · maybe more: its message";
    for size in SIZES {
        let a = on(more(15), size);
        let lines = lines_of(&a, size.0, size.1);
        let at = row_with(&lines, want);
        assert!(lines[at - 1].contains("Delivery address"), "{lines:?}");
        assert!(at < row_with(&lines, "Where does the store's"), "{lines:?}");
        let on = links(&a, size);
        let here = |l: &(u16, String, String)| usize::from(l.0) == at && l.1 == "issue #52";
        assert!(on.iter().any(here), "{on:?}");
    }
    // What couldn't be read is said beside steps, too.
    let mut v = more(15);
    v["brief"]["todo_more"] = json!([]);
    v["brief"]["todo_unread"] = json!(["issue #57"]);
    row(&on(v.clone(), SIZES[0]), "couldn't read #57");
    // Whole: nothing is said.
    v["brief"]["todo_unread"] = json!([]);
    let text = screen(&on(v, SIZES[0]), 120, 40);
    assert!(!text.contains("more"), "{text}");
}

/// Only where it is known that nothing was said is it told so.
#[test]
fn no_steps_found_says_where_they_may_be() {
    let want = "I found no steps · issue #52 may have them · couldn't read #57";
    for size in SIZES {
        let a = on(more(16), size);
        let lines = lines_of(&a, size.0, size.1);
        let at = row_with(&lines, want);
        assert!(lines[at - 1].contains("Your job   Update"), "{lines:?}");
        assert!(!lines.concat().contains("didn't say"), "{lines:?}");
        assert!(links(&a, size).iter().any(|l| usize::from(l.0) == at));
        let mut a = a;
        press(&mut a, KeyCode::Right);
        let text = screen(&a, size.0, size.1);
        assert!(
            a.assistant.card_open() && text.contains("Your job"),
            "{text}"
        );
    }
    // From an agent that doesn't tell.
    let mut v = samples("needs_you", &[7]).remove(0);
    let a = on(v.clone(), SIZES[0]);
    row(&a, "It didn't say what to change");
    assert!(!screen(&a, 120, 40).contains("I found no steps"));
    v["brief"].as_object_mut().unwrap().remove("todo_none");
    let text = screen(&on(v, SIZES[0]), 120, 40);
    assert!(text.contains("I found no steps"), "{text}");
    assert!(!text.contains("didn't say what"), "{text}");
}

/// Where the list is cut, how many there are and what is missing stay, wherever it is scrolled to.
#[test]
fn a_cut_list_keeps_its_count_and_what_is_missing() {
    let want = "24 steps · at least 2 more not shown: issue #52";
    for (steps, size) in [(24, (80, 24)), (24, (120, 40)), (12, (80, 24))] {
        let want = want.replace("24", &steps.to_string());
        let mut a = on(long(steps), size);
        for card in [false, true] {
            if card {
                a = on(long(steps), size);
                press(&mut a, KeyCode::Right);
                if !a.assistant.card_open() {
                    press(&mut a, KeyCode::Right);
                }
                assert!(a.assistant.card_open());
            }
            let first = screen(&a, size.0, size.1);
            assert!(card || first.contains("Box 1 "), "{first}");
            // Some of the steps, wherever it is.
            let mut seen = std::collections::BTreeSet::<usize>::new();
            for n in 0..40 {
                let text = screen(&a, size.0, size.1);
                assert!(text.contains(&want), "card: {card}, {n}: {text}");
                let lines = lines_of(&a, size.0, size.1);
                let at = row_with(&lines, &want);
                let here = links(&a, size);
                let here = here.iter().any(|l| usize::from(l.0) == at);
                assert!(here, "its link, card: {card}, {n}: {text}");
                let all = 1..=steps;
                seen.extend(all.filter(|n| text.contains(&format!("Box {n} "))));
                let down = [KeyCode::Down, KeyCode::PageDown][usize::from(card)];
                press(&mut a, down);
            }
            assert_eq!(seen.len(), steps, "card: {card}: {seen:?}");
        }
    }
}

/// What stays in sight leaves room for the answers: `enter` still sends from a small card.
#[test]
fn a_long_job_is_answered_on_its_card() {
    let mut a = on(long(24), (80, 24));
    press(&mut a, KeyCode::Right);
    if !a.assistant.card_open() {
        press(&mut a, KeyCode::Right);
    }
    ch(&mut a, '1');
    later(&mut a, KeyCode::Enter);
    assert_eq!(sent(&mut a)[0].picked, ["Done, the form is updated"]);
}

/// The row of a closed job doesn't count what is here as all there is.
#[test]
fn a_closed_job_counts_what_is_not_here() {
    let closed = |v: Value| {
        let mut a = page_with(samples("needs_you", &[4]), vec![v], vec![]);
        sized(&mut a, 120, 40);
        for _ in 0..12 {
            if screen(&a, 120, 40).contains("❯ Your jobs") {
                break;
            }
            press(&mut a, KeyCode::Down);
        }
        press(&mut a, KeyCode::Right);
        row(&a, "Store data form  ")
    };
    let has = |v: Value, want: &str| {
        let line = closed(v);
        assert!(line.contains(&format!("a job for you · {want} ")), "{line}");
    };
    has(more(15), "5+ steps");
    let mut v = more(15);
    v["brief"]["todo_more"] = json!([{"from": "message", "left": 2}]);
    has(v.clone(), "5 steps");
    v["brief"]["todo_more"] = json!([{"from": "message", "maybe": true}]);
    has(v.clone(), "3+ values");
    v["brief"]["todo"][0]["open"] = json!(true);
    has(v.clone(), "3+ values, 1 not settled");
    v["brief"]["todo_more"] = json!([]);
    v["brief"]["todo_unread"] = json!(["issue #57"]);
    has(v, "3+ values, 1 not settled");
    has(more(16), "no steps found");
    has(samples("needs_you", &[7]).remove(0), "steps missing");
}

/// An item of a list that is still to be decided is told apart, with what the list says.
#[test]
fn a_step_to_be_decided_has_its_note() {
    let mut v = more(15);
    v["brief"]["todo"][2] = json!({"do": "Delivery address", "open": true,
        "note": "to be decided", "from": "issue #52"});
    let a = on(v, SIZES[1]);
    let text = screen(&a, 80, 24);
    assert!(text.contains("not settled · to be decided"), "{text}");
}

/// A `todo_more` this version can't read costs itself alone.
#[test]
fn what_is_missing_may_be_unreadable() {
    let mut v = more(15);
    v["brief"]["todo_more"] = json!("two");
    let a = on(v, SIZES[0]);
    row(&a, "Delivery address");
}
