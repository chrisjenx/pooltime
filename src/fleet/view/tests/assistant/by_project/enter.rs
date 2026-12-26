//! `enter` alone always gets there: whatever is asked, on whatever screen, it is read a screen at a
//! time and then goes, or the window is too small for it.

use super::asked::at;
use super::dialog::samples;
use super::gate::{by_hand, draw, keys, status, went};
use super::*;

const TOO_SMALL: &str = "the window is too small to show it all: not sent";

/// What a question is made of.
#[derive(Clone, Copy, Debug)]
enum Made {
    List,
    /// The same line of code again and again.
    Code,
    Prose,
}

const MADE: [Made; 3] = [Made::List, Made::Code, Made::Prose];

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
fn press_through(v: Value, size: (u16, u16), most: u64) -> Result<(), String> {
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
    for n in 0..most {
        let at = start + Duration::from_secs(2 * n);
        a.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), at);
        if went(&mut a) > 0 {
            return Ok(());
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
        if seen.contains(&now) {
            return Err(format!("the same again at {n} ({}): {now}", status(&a)));
        }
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
                        if let Err(e) = press_through(of_it, (w, h), most) {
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

#[test]
fn enter_alone_gets_there() {
    walk(&[60, 80], &[14, 24], &[2, 13], true);
    walk(&[120], &[20], &[26], true);
}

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
