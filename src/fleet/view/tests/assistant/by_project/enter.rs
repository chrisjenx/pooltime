//! `enter` alone always gets there: whatever is asked, on whatever screen, it is read a screen at a
//! time and then goes, or the window is too small for it.

use super::asked::at;
use super::dialog::samples;
use super::gate::{by_hand, draw, keys, status, went};
use super::*;
use crate::fleet::view::assistant::rich::Row;

const TOO_SMALL: &str = "the window is too small to show it all: not sent";

/// What a question is made of.
#[derive(Clone, Copy, Debug)]
enum Made {
    List,
    /// The same line of code again and again.
    Code,
    Prose,
    /// It asks first, and what it hangs on comes last.
    Condition,
}

const MADE: [Made; 4] = [Made::List, Made::Code, Made::Prose, Made::Condition];

/// Words that no other part of what is asked has: one for each of the `n` lines of question `of`.
fn marks(n: usize, of: usize) -> impl Iterator<Item = String> {
    (1..=n).map(move |k| format!("q{of}k{k}z"))
}

/// A question of about `n` lines.
fn question(made: Made, n: usize, of: usize) -> String {
    let ask = format!("Which of them is right for part {of}?");
    match made {
        Made::List => {
            let all = (1..n).map(|k| format!("{k}. The part {k} of it as it is now"));
            let all: Vec<String> = all.chain([ask]).collect();
            all.join("\n")
        }
        Made::Code => {
            let code = "make check\n".repeat(n.saturating_sub(1));
            match n {
                1 => ask,
                _ => format!("{ask}\n```\n{code}```"),
            }
        }
        Made::Prose => {
            let all = (1..n).map(|k| {
                format!(
                    "Sentence {k} says what was tried on the staging shop and what came of it there."
                )
            });
            all.chain([ask]).collect::<Vec<_>>().join(" ")
        }
        Made::Condition => {
            let all =
                marks(n, of).map(|m| format!("what came in since the copy of May is lost {m}"));
            let all = all.collect::<Vec<_>>().join(", ");
            format!("Shall I drop part {of} now? If I do, {all}.")
        }
    }
}

/// A decision with `of` questions of `n` lines each. `lasting`: the answer deletes something.
fn dialog(made: Made, n: usize, of: usize, lasting: bool) -> Value {
    let mut v = samples("needs_you", &[9]).remove(0);
    let first = if lasting {
        "Delete the old one"
    } else {
        "The first"
    };
    let all: Vec<Value> = (1..=of)
        .map(|k| {
            json!({"question": question(made, n, k), "header": format!("Part {k}"),
                "multi_select": false, "whose": "its",
                "options": [{"label": first, "description": "As it was before."},
                    {"label": "The second", "description": "As it is on the staging shop."}],
                "pick": [0], "basis": "rule", "why": "Your rule: small things first"})
        })
        .collect();
    v.as_object_mut().unwrap().remove("unread");
    v["question"] = all[0]["question"].clone();
    v["asked"] = json!({"at": NOW - 60_000, "text": "It is done.", "dialog": all});
    v["brief"]["dialog"] = json!(all);
    v
}

/// Press `enter` until it goes or is said to be too small. What went wrong, if anything did.
/// Every one of `marks` was on some screen by then.
fn press_through(v: Value, size: (u16, u16), most: u64, marks: &[String]) -> Result<(), String> {
    let mut a = by_hand(at(v, size), size);
    let body = |a: &App| -> String {
        let all = draw(a, size);
        let from = all.lines().skip(3);
        let end = from.clone().position(|l| l.starts_with("❯ / to start"));
        from.take(end.unwrap_or(usize::MAX))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let start = Instant::now() + Duration::from_secs(2);
    let mut seen = vec![body(&a)];
    let mut places = vec![(0, seen[0].clone())];
    for n in 0..most {
        let at = start + Duration::from_secs(2 * n);
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), at);
        if went(&mut a) > 0 {
            let not = |m: &&String| !seen.iter().any(|s| s.contains(m.as_str()));
            return match marks.iter().find(not) {
                Some(m) => Err(format!("{m} was not read: {}", seen[seen.len() - 1])),
                None => Ok(()),
            };
        }
        let now = body(&a);
        // What it says `enter` does, it did.
        if seen.last().is_some_and(|s| s.contains("enter to submit")) {
            return Err(format!("said it sends at {n}: {}", seen[seen.len() - 1]));
        }
        if status(&a) == TOO_SMALL {
            // A row of the question, two of the answer, two of what it does, and what is cut.
            return match a.page + 1 < 9 {
                true => Ok(()),
                false => Err(format!("too small at {n}: {now}")),
            };
        }
        // Two questions may read the same, further down.
        let is = (a.assistant.card_scroll(), now.clone());
        if places.contains(&is) {
            return Err(format!("the same again at {n} ({}): {now}", status(&a)));
        }
        places.push(is);
        seen.push(now);
    }
    Err(format!("never: {}", seen.pop().unwrap_or_default()))
}

/// `few`: one or three questions, and what lasts only at every other one.
fn walk(widths: &[u16], heights: &[u16], lengths: &[usize], few: bool) {
    let at = |w: u16, h: u16| {
        let (mut all, mut wrong) = (0, Vec::new());
        for made in MADE {
            for &n in lengths {
                for of in 1..=4 {
                    for lasting in [false, true] {
                        if few && (of % 2 == 0 || lasting != (of == 3)) {
                            continue;
                        }
                        all += 1;
                        // Of each question a row a time at the worst.
                        let most = 20 + 4 * (of * n) as u64;
                        let of_it = dialog(made, n, of, lasting);
                        let marks: Vec<String> = match made {
                            Made::Condition => (1..=of).flat_map(|of| marks(n, of)).collect(),
                            _ => Vec::new(),
                        };
                        if let Err(e) = press_through(of_it, (w, h), most, &marks) {
                            let what = format!("{w}x{h} {made:?} {n} lines, {of} questions");
                            wrong.push((format!("{what}, lasting {lasting}"), e));
                        }
                    }
                }
            }
        }
        (all, wrong)
    };
    let sizes: Vec<(u16, u16)> = (widths.iter())
        .flat_map(|w| heights.iter().map(|h| (*w, *h)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new((0, Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(1, usize::from) {
            s.spawn(|| loop {
                let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((w, h)) = sizes.get(n) else {
                    break;
                };
                let (all, wrong) = at(*w, *h);
                let mut done = done.lock().unwrap();
                done.0 += all;
                done.1.extend(wrong);
            });
        }
    });
    let (all, wrong) = done.into_inner().unwrap();
    let names: Vec<&str> = wrong.iter().map(|(n, _)| n.as_str()).take(60).collect();
    let first = wrong.first().map_or("", |(_, e)| e.as_str());
    let of = wrong.len();
    assert!(wrong.is_empty(), "{of} of {all}: {names:#?}\n{first}");
}

/// The rows of the question on a screen, as numbers.
fn parts(s: &str) -> Vec<usize> {
    let of = |l: &str| l.split_once("make part-")?.1.trim().parse().ok();
    s.lines().filter_map(of).collect()
}

/// One question with 25 commands under it.
fn of_parts() -> Value {
    let mut v = dialog(Made::Code, 26, 1, false);
    let all: String = (1..26).map(|n| format!("make part-{n}\n")).collect();
    let q = json!(format!("Which of them is right?\n```\n{all}```"));
    v["question"] = q.clone();
    for of in ["brief", "asked"] {
        v[of]["dialog"][0]["question"] = q.clone();
    }
    v
}

/// Rows that were read at another width are others: nothing goes before all were in sight as they are.
#[test]
fn a_new_width_is_read_anew() {
    let mut a = by_hand(at(of_parts(), (80, 20)), (80, 20));
    keys(
        &mut a,
        (80, 20),
        &[KeyCode::Right, KeyCode::Enter, KeyCode::Enter],
    );
    let s = draw(&a, (80, 20));
    assert!(parts(&s).iter().all(|n| *n > 1), "{s}");
    assert_eq!(went(&mut a), 0);
    let size = (100, 20);
    super::dialog::sized(&mut a, size.0, size.1);
    let mut read = parts(&draw(&a, size));
    for _ in 0..40 {
        later(&mut a, KeyCode::Enter);
        if went(&mut a) > 0 {
            break;
        }
        read.extend(parts(&draw(&a, size)));
    }
    let missed: Vec<usize> = (1..26).filter(|n| !read.contains(n)).collect();
    assert!(missed.is_empty(), "{missed:?} not read at the new width");
}

/// What was read at one decision counts for no other, and not when it is come back to.
#[test]
fn what_was_read_is_of_one_decision() {
    let size = (80, 20);
    let other = of_parts();
    let mut one = of_parts();
    one["id"] = json!(8);
    let mut a = by_hand(super::dialog::page_of(vec![one, other]), size);
    let presses = |a: &mut App| {
        (0..40)
            .find(|_| {
                keys(a, size, &[KeyCode::Enter]);
                went(a) > 0
            })
            .expect("it goes")
    };
    // How many it takes, with the other one read or not.
    super::dialog::go(&mut a, 8);
    keys(&mut a, size, &[KeyCode::Right]);
    let s = draw(&a, size);
    let n = presses(&mut a);
    assert!(n > 2, "{n}: {s}");
    // Left when all of it was read, it is read from its beginning.
    super::dialog::go(&mut a, 9);
    keys(&mut a, size, &[KeyCode::Right]);
    keys(&mut a, size, &vec![KeyCode::Enter; n]);
    assert_eq!(went(&mut a), 0);
    keys(&mut a, size, &[KeyCode::Left]);
    super::dialog::go(&mut a, 8);
    draw(&a, size);
    super::dialog::go(&mut a, 9);
    keys(&mut a, size, &[KeyCode::Right]);
    assert_eq!(presses(&mut a), n);
}

/// A question that has more than a row beside the answers together is there in all of them, or is read on its
/// own tab first: from the page and from the card.
#[test]
fn a_condition_at_its_end_is_read_first() {
    for size in [(120, 40), (80, 24), (60, 16)] {
        for card in [false, true] {
            for n in 1..=4 {
                let mut a = by_hand(at(dialog(Made::Condition, n, 3, false), size), size);
                let mut seen = draw(&a, size);
                if card {
                    keys(&mut a, size, &[KeyCode::Right]);
                    seen.push_str(&draw(&a, size));
                }
                let mut gone = false;
                for _ in 0..60 {
                    let all = (1..=3).flat_map(|of| marks(n, of));
                    let missing: Vec<String> = all.filter(|m| !seen.contains(m.as_str())).collect();
                    keys(&mut a, size, &[KeyCode::Enter]);
                    gone = went(&mut a) > 0;
                    if gone {
                        assert!(missing.is_empty(), "{size:?} {card} {n}: {missing:?}");
                        break;
                    }
                    seen.push_str(&draw(&a, size));
                }
                assert!(gone, "{size:?} {card} {n}: {}", draw(&a, size));
            }
        }
    }
    // Where there is room it is whole beside its answer, and one `enter` sends it.
    let size = (120, 40);
    let mut a = by_hand(at(dialog(Made::Condition, 2, 3, false), size), size);
    let s = draw(&a, size);
    assert!(s.contains("Submit answers"), "{s}");
    for m in (1..=3).flat_map(|of| marks(2, of)) {
        assert!(s.contains(&m), "{m}: {s}");
    }
    keys(&mut a, size, &[KeyCode::Enter]);
    assert_eq!(went(&mut a), 1);
}

/// Beside its answer a question has no marks of markdown, as on its own tab.
#[test]
fn a_question_beside_its_answer_has_no_marks() {
    let mut v = dialog(Made::List, 1, 2, false);
    let q = json!("Is **the old one** in `docs/old.md` [still used](https://example.com/used)?");
    for of in ["brief", "asked"] {
        v[of]["dialog"][0]["question"] = q.clone();
    }
    for card in [false, true] {
        let mut a = by_hand(at(v.clone(), (120, 40)), (120, 40));
        if card {
            keys(&mut a, (120, 40), &[KeyCode::Right]);
        }
        let s = draw(&a, (120, 40));
        assert!(s.contains("Submit answers"), "{s}");
        assert!(
            s.contains("Is the old one in docs/old.md still used?"),
            "{s}"
        );
    }
}

/// Of several questions where any may be ticked the keys say where `enter` goes from there.
#[test]
fn boxes_among_several_say_where_enter_goes() {
    for size in [(120, 40), (80, 24), (60, 24)] {
        let mut v = dialog(Made::List, 1, 3, false);
        for of in ["brief", "asked"] {
            for q in v[of]["dialog"].as_array_mut().unwrap() {
                q["multi_select"] = json!(true);
                q["pick"] = json!([]);
            }
        }
        let mut a = by_hand(at(v, size), size);
        let hint = |a: &App| {
            let s = draw(a, size);
            let l = s.lines().find(|l| l.contains("to toggle"));
            l.unwrap_or_else(|| panic!("{s}")).trim().to_owned()
        };
        assert!(
            hint(&a).ends_with("then enter for the next question"),
            "{}",
            hint(&a)
        );
        keys(&mut a, size, &[KeyCode::Char('1')]);
        assert!(
            hint(&a).ends_with("· enter for the next question"),
            "{}",
            hint(&a)
        );
        keys(
            &mut a,
            size,
            &[KeyCode::Enter, KeyCode::Char('1'), KeyCode::Enter],
        );
        assert!(
            hint(&a).ends_with("then enter for all 3 answers"),
            "{}",
            hint(&a)
        );
        keys(&mut a, size, &[KeyCode::Char('1')]);
        assert!(
            hint(&a).ends_with("· enter for all 3 answers"),
            "{}",
            hint(&a)
        );
        keys(&mut a, size, &[KeyCode::Enter]);
        assert!(draw(&a, size).contains("Part 3:"));
    }
}

/// The rows that the answers together have of the question `n` of `of` rows, but for `not`.
fn beside(n: usize, of: usize, not: Option<usize>) -> Vec<Row> {
    let all = (0..of).filter(|at| Some(*at) != not);
    all.map(|at| Row::Asks { n, at, of }).collect()
}

/// A question counts as read with all of its rows, on its own tab and beside its answer.
#[test]
fn one_row_that_was_not_on_screen_is_not_read() {
    let press = |a: &mut App| {
        later(a, KeyCode::Enter);
        went(a)
    };
    let last: Vec<Row> = (0..9).flat_map(|n| [Row::Must(n), Row::Does(n)]).collect();
    // On its own: item 4 has one row, this one has three.
    let v = dialog(Made::Condition, 3, 1, false);
    for not in 0..9 {
        let mut a = by_hand(at(v.clone(), (120, 40)), (120, 40));
        a.assistant.forget_read();
        let rows = |not: Option<usize>| {
            let all = (0..9).filter(|n| Some(*n) != not).map(Row::Read);
            [all.collect(), last.clone()].concat()
        };
        a.assistant_drew(120, &[], &rows(Some(not)), Instant::now());
        let of = a.assistant.rows_read(9, 0).1;
        assert!(of > 1);
        assert_eq!(press(&mut a), usize::from(not >= of), "row {not} of {of}");
    }
    let v = dialog(Made::Condition, 2, 2, false);
    for not in 0..2 {
        for of in 0..2 {
            let mut a = by_hand(at(v.clone(), (120, 40)), (120, 40));
            a.assistant.forget_read();
            let mut rows = [(0..40).map(Row::Read).collect(), last.clone()].concat();
            for n in 0..2 {
                rows.extend(beside(n, 2, (n == of).then_some(not)));
            }
            a.assistant_drew(120, &[], &rows, Instant::now());
            assert_eq!(press(&mut a), 0, "row {not} of question {of}");
            let mut a = by_hand(at(v.clone(), (120, 40)), (120, 40));
            a.assistant.forget_read();
            // The other row a frame later is enough.
            a.assistant_drew(120, &[], &rows, Instant::now());
            rows.extend(beside(of, 2, Some(1 - not)));
            a.assistant_drew(120, &[], &rows, Instant::now());
            assert_eq!(press(&mut a), 1, "row {not} of question {of}");
        }
    }
}

/// The answers together are not read any more once a question reads otherwise, whatever was answered.
#[test]
fn answers_to_another_question_are_read_anew() {
    const ANSWERS: usize = usize::MAX;
    let v = dialog(Made::Condition, 2, 2, false);
    let mut a = by_hand(at(v.clone(), (120, 40)), (120, 40));
    keys(&mut a, (120, 40), &[KeyCode::Right]);
    let (had, of) = a.assistant.rows_read(9, ANSWERS);
    assert!(had == of && of > 4, "{had} of {of}");
    let mut other = v;
    for by in ["brief", "asked"] {
        let q = &mut other[by]["dialog"][1]["question"];
        *q = json!(q.as_str().unwrap().replace("part 2", "part 7"));
    }
    load(&mut a, overview(vec![other], vec![], vec![]), vec![]);
    a.assistant_drew(120, &[], &[Row::Read(0)], Instant::now());
    assert_eq!(a.assistant.rows_read(9, ANSWERS), (1, of));
}

/// What was read is forgotten once another decision is on screen.
#[test]
fn nothing_read_is_kept_for_another_decision() {
    let v = dialog(Made::Condition, 2, 2, false);
    let mut other = v.clone();
    other["id"] = json!(8);
    let mut a = by_hand(super::dialog::page_of(vec![v, other]), (120, 40));
    super::dialog::go(&mut a, 9);
    draw(&a, (120, 40));
    assert_ne!(a.assistant.rows_read(9, 0).0, 0);
    super::dialog::go(&mut a, 8);
    draw(&a, (120, 40));
    assert_ne!(a.assistant.rows_read(8, 0).0, 0);
    assert_eq!(a.assistant.rows_read(9, 0).0, 0);
}

/// Rows under a list of completions were not on screen, such as the one that says what `enter` does.
#[test]
fn rows_under_the_completions_are_not_seen() {
    let size = (80, 24);
    let v = samples("needs_you", &[4]);
    let a = by_hand(super::dialog::page_of(v), size);
    let mut a = super::writing::files_at(a, 12);
    let s = draw(&a, size);
    assert!(
        s.contains("@src/file") && !s.contains("enter to submit"),
        "{s}"
    );
    assert!(!a.assistant.frame_whole(), "{s}");
    keys(&mut a, size, &[KeyCode::Esc]);
    let s = draw(&a, size);
    assert!(
        s.contains("enter to submit") && a.assistant.frame_whole(),
        "{s}"
    );
}

/// What has room only while the row of keys is a short one was on screen for a moment: it is not read by that.
#[test]
fn what_shows_for_one_frame_is_not_read() {
    for (size, n, of) in [((60, 25), 1, 4), ((80, 22), 1, 3), ((100, 21), 3, 2)] {
        let v = dialog(Made::Condition, n, of, false);
        let mut a = by_hand(at(v, size), size);
        let (first, then) = (draw(&a, size), draw(&a, size));
        assert_eq!(first, then, "{size:?}");
        keys(&mut a, size, &[KeyCode::Enter]);
        assert_eq!(went(&mut a), 0, "{size:?} {then}");
    }
}

fn enter_alone_gets_there(w: u16, h: u16, lengths: &[usize]) {
    walk(&[w], &[h], lengths, true);
}

in_parts!(enter_alone_gets_there:
    short_at_60x14(60, 14, &[1, 2, 3]), long_at_60x14(60, 14, &[13]),
    short_at_80x14(80, 14, &[1, 2, 3]), long_at_80x14(80, 14, &[13]),
    at_60x24(60, 24, &[1, 2, 3, 13]), at_80x24(80, 24, &[1, 2, 3, 13]),
    at_120x20(120, 20, &[26]),
);

/// Every size: by hand, as it takes minutes.
#[test]
#[ignore]
fn enter_alone_gets_there_on_every_screen() {
    let of = |name: &str, or: &str| std::env::var(name).unwrap_or_else(|_| or.to_owned());
    let widths: Vec<u16> = (60..=160)
        .step_by(of("BY", "10").parse().unwrap())
        .collect();
    let heights: Vec<u16> = (14..=50).collect();
    walk(
        &widths,
        &heights,
        &[1, 2, 3, 4, 5, 8, 13, 25, 26, 40, 60],
        false,
    );
}
