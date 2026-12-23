//! Keys, refreshes and answers that come back, at random: no answer reaches another item or
//! question, no word the owner typed is lost, and nothing goes that was not on screen.

use super::*;

/// The next of a fixed run of numbers.
fn next(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

fn part(label: &str) -> Value {
    json!({"label": label, "ask": format!("Which {label}?"), "options": ["Aa", "Bb", "Cc"],
        "pick": 1, "basis": "rule"})
}

/// Up to three decisions, each with two or three questions of its own in some order.
fn some(s: &mut u64) -> Vec<Value> {
    let mut out = Vec::new();
    for id in 1..=3 {
        if next(s).is_multiple_of(8) {
            continue;
        }
        let mut labels: Vec<String> = (["P", "Q", "R"].iter())
            .filter(|_| !next(s).is_multiple_of(4))
            .map(|l| format!("{l}{id}"))
            .collect();
        if labels.len() < 2 {
            labels = vec![format!("P{id}"), format!("Q{id}")];
        }
        if next(s).is_multiple_of(2) {
            labels.reverse();
        }
        let mut v = several(id, &format!("n{id}"));
        v["always_ask"] = json!(false);
        v["reason"] = json!("judge held it for the owner");
        v["brief"]["parts"] = labels.iter().map(|l| part(l)).collect();
        out.push(v);
    }
    out
}

#[test]
fn no_answer_goes_astray_and_no_word_is_lost() {
    let mut went = 0;
    // The last one found that words could be lost under an answer that came back.
    for seed in (1..40u64).chain([115]) {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let first = some(&mut s);
        if first.is_empty() {
            continue;
        }
        let mut a = paged(home(first));
        a.width = 120;
        let mut t = Instant::now() + Duration::from_secs(1000);
        // What was typed, what was sent, and what was done, to say when it fails.
        let (mut typed, mut sent, mut log) = (0, String::new(), Vec::new());
        for _ in 0..50 {
            t += Duration::from_millis([90, 300, 900, 2500][next(&mut s) as usize % 4]);
            let key = match next(&mut s) % 18 {
                0..=3 => KeyCode::Enter,
                4 => KeyCode::Char('1'),
                5 => KeyCode::Tab,
                6 | 7 if !a.assistant.writing() => {
                    key_at(&mut a, KeyCode::Char(' '), t);
                    if a.assistant.writing() {
                        typed += 1;
                        let (id, label) = a.assistant.asked_here();
                        let word = format!(" w{typed}_{id}_{label}w ");
                        log.push(format!("type{word}"));
                        a.paste(&word, t);
                    }
                    continue;
                }
                8 => KeyCode::Esc,
                9 if !a.assistant.writing() => KeyCode::Down,
                10 if !a.assistant.writing() => KeyCode::Up,
                11 => KeyCode::Char('y'),
                12 => KeyCode::Char('u'),
                13 if !a.assistant.writing() => match a.assistant.card_open() {
                    true => KeyCode::Left,
                    false => KeyCode::Right,
                },
                _ => {
                    let all = some(&mut s);
                    log.push(format!("refresh {}", all.len()));
                    load(&mut a, overview(all, vec![], vec![]), vec![]);
                    continue;
                }
            };
            log.push(format!("{key:?}"));
            // Only one thing is said of `enter`.
            for w in [80, 120] {
                let foot = a.assistant_footer(w);
                let enters = foot.split(" · ").filter(|k| k.starts_with("enter")).count();
                assert!(enters <= 1, "{seed}: {foot} {log:?}");
            }
            // Off the page and on it again.
            let before = (a.assistant.card_id(), a.assistant.reply_text());
            let held = a.assistant.held_text();
            let sends = key == KeyCode::Enter || key == KeyCode::Char('y');
            let shown = (sends && !before.1.is_empty()).then(|| screen(&a, 120, 60));
            key_at(&mut a, key, t);
            if !a.assistant.on_page() && !a.assistant.card_open() {
                key_at(&mut a, KeyCode::Enter, t);
            }
            // What was just held is the open decision's, as it stood there.
            if let Some((id, text)) = a.assistant.held_text().filter(|h| Some(h) != held.as_ref()) {
                if let Some(shown) = shown {
                    for w in text.split_whitespace().filter(|w| w.contains('_')) {
                        assert!(shown.contains(w), "{seed}: {w} {log:?} {shown}");
                    }
                    assert_eq!((Some(id), text), before, "{seed}: {log:?}");
                }
            }
            for act in a.assistant_tick(t) {
                let Action::AssistantAnswer { id, text, .. } = act else {
                    continue;
                };
                went += 1;
                for line in text.lines() {
                    let label = line.split(':').next().unwrap();
                    for w in line.split_whitespace().filter(|w| w.contains('_')) {
                        let own = format!("_{id}_{label}w");
                        assert!(w.contains(&own), "{seed}: {id} {text:?} {log:?}");
                    }
                }
                log.push(format!("sent {id} {text:?}"));
                match next(&mut s) % 3 {
                    0 => a.assistant_restore(id, text, "no server".into(), false, t),
                    1 => a.assistant_conflict(id, text, "it moved on".into(), t),
                    _ => sent.push_str(&text),
                }
            }
            let kept = format!("{sent}{}", a.assistant.every_word());
            for n in 1..=typed {
                assert!(kept.contains(&format!("w{n}_")), "{seed}: w{n} {log:?}");
            }
        }
    }
    assert!(went > 40, "{went}");
}

/// Over two projects, with every answer confirmed: the footer never says two things of `enter`,
/// and sends what it says it sends.
#[test]
fn the_footer_says_one_thing_of_enter() {
    let (mut sends, mut goes) = (0, 0);
    for seed in 1..60u64 {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut all = vec![ask(1, "one", "A?"), several(2, "two")];
        all[1]["project"] = json!("acme/trip-planner");
        let mut a = paged(home(all));
        let mut t = Instant::now() + Duration::from_secs(1000);
        let mut log = Vec::new();
        // The first project's only one is answered first: nothing is left there then.
        let first = [' ', 'x'].map(KeyCode::Char).into_iter();
        let mut first = first.chain([KeyCode::Enter, KeyCode::Up]);
        for _ in 0..60 {
            t += Duration::from_secs(2);
            let any = match next(&mut s) % 12 {
                0..=3 => KeyCode::Enter,
                4 => KeyCode::Tab,
                5 => KeyCode::Char('1'),
                6 | 7 => KeyCode::Char(' '),
                8 => KeyCode::Esc,
                9 => KeyCode::Up,
                10 => KeyCode::Down,
                _ => KeyCode::Char('y'),
            };
            let key = first.next().unwrap_or(any);
            log.push(key);
            let foot = a.assistant_footer(80);
            let held = a.assistant.held_text();
            key_at(&mut a, key, t);
            if key == KeyCode::Enter && a.assistant.held_text() != held {
                sends += 1;
                assert!(foot.starts_with("enter send"), "{seed}: {foot} {log:?}");
            }
            goes += usize::from(foot.starts_with("enter next project"));
            for act in a.assistant_tick(t + Duration::from_secs(6)) {
                if let Action::AssistantAnswer { id, .. } | Action::AssistantSay { id, .. } = act {
                    a.assistant_sent(id, t);
                }
            }
            for w in [80, 120] {
                let foot = a.assistant_footer(w);
                let enters = foot.split(" · ").filter(|k| k.starts_with("enter"));
                assert!(enters.count() <= 1, "{seed}: {foot} {log:?}");
            }
        }
    }
    assert!(sends > 40 && goes > 40, "{sends} {goes}");
}
