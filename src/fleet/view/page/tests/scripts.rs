//! A script or other stages that want the owner's yes: a yes is only ever to what stood on the screen.

use super::levels::{at, shop};
use super::shots::{less, open};
use super::*;
use crate::fleet::list::levels::Said;

pub(super) const NEWS: &str = "#!/bin/sh
# Passes when the news page of the shop has each link of the request.
page=$(curl -fsS https://shop.example/news) || exit 1
for l; do echo \"$page\" | grep -qF -- \"$l\" || missing=1; done
[ \"$missing\" ] || [ $# = 0 ] && echo \"not yet\" || echo passed
";

/// 64 lines; the last one deletes.
pub(super) fn live(servers: &str) -> String {
    let mut s = format!(
        "#!/bin/bash
# Passes when every server of the shop runs a version with the change in it.
set -euo pipefail
change=$(gh pr view \"$1\" --json mergeCommit -q .mergeCommit.oid)
servers=\"{servers}\"
work=$(mktemp -d)

fetch_version() {{
  curl -fsS --max-time 10 \"https://$1/version\"
}}

has_change() {{
  git merge-base --is-ancestor \"$change\" \"$1\"
}}

git fetch -q origin
"
    );
    for i in 17..59 {
        s += &format!("echo \"step {i}\" >&2\n");
    }
    s + "if [ \"$missing\" -gt 0 ]; then\n  echo \"not yet\"\nelse\n  echo passed\nfi\nrm -rf \"$work\"\n"
}

pub(super) fn clear(script: &str) -> Value {
    json!({"result": "clear", "says": "", "lines": [], "found": [],
        "digest": crate::release::sha256_hex(script.as_bytes()), "at": NOW - 4 * MINUTE})
}

pub(super) fn doubt(script: &str) -> Value {
    let says = "It seems to delete or overwrite something.";
    let mut r = clear(script);
    (r["result"], r["says"], r["lines"]) = (json!("doubt"), json!(says), json!([64]));
    r["found"] = json!([{"kind": "deletes", "says": says, "lines": [64]}]);
    r
}

pub(super) fn proposal(step: &str, script: &str) -> Value {
    let does = match step {
        "live" => {
            "Asks each server of the shop for its version, and looks whether the change is in it."
        }
        _ => "Looks whether the news page of the shop has the links of the request.",
    };
    json!({
        "what": {"kind": "check", "name": step, "step": step, "does": does, "script": script},
        "why": "Today a session says so. 2 of the last 9 times it was wrong.",
        "by": {"id": "s-news", "name": "Shop: news"},
        "at": NOW - 5 * MINUTE, "reading": clear(script),
    })
}

/// The shop with two more steps that a script can check.
pub(super) fn steps(keep: &[&str]) -> Value {
    let mut l = shop(keep);
    let stages = l["about"]["stages"].as_array_mut().unwrap();
    stages.push(json!({"name": "live", "group": "done"}));
    stages.push(json!({"name": "announced", "group": "done"}));
    l["runs_on"] = json!(["mini-1", "mini-2"]);
    l
}

/// The script that has their yes for `step`.
pub(super) fn approved(l: &mut Value, step: &str, script: &str, change: u64, ago: u64) {
    l["about"]["checks"][step] = json!({"does": "x", "script": script,
        "digest": crate::release::sha256_hex(script.as_bytes()),
        "since": NOW - ago, "change": change});
    let stages = l["about"]["stages"].as_array_mut().unwrap();
    let its = stages.iter_mut().find(|s| s["name"] == step).unwrap();
    its["check"] = json!(step);
}

/// The page with `change` as C1, opened.
pub(super) fn asked(l: &mut Value, change: Value, size: (u16, u16)) -> Page_ {
    l["changes"]["C1"] = change;
    let mut p = open(l, less(&["Q2"]).1, size);
    p.quick(KeyCode::Esc);
    at(&mut p, Spot::Question(Key::Change(1)));
    p.key(KeyCode::Enter);
    p
}

fn news(size: (u16, u16)) -> (Page_, Value) {
    let mut l = steps(&["Q2"]);
    let p = asked(&mut l, proposal("announced", NEWS), size);
    (p, l)
}

fn next(p: &mut Page_, l: &mut Value) {
    l["rev"] = json!(l["rev"].as_u64().unwrap() + 1);
    p.come(l);
}

/// Another script in the place of C1, as the server has it then.
pub(super) fn replaced(l: &mut Value, script: &str) {
    l["changes"]["C1"]["settled_at"] = json!(NOW - 2 * MINUTE);
    l["changes"]["C1"]["settled"] = json!("another took its place");
    let mut c = proposal("announced", script);
    c["what"]["does"] = json!("Looks whether the blog of the shop has the links of the request.");
    (c["follows"], c["at"]) = (json!(1), json!(NOW - 2 * MINUTE));
    l["changes"]["C2"] = c;
}

pub(super) fn blog() -> String {
    NEWS.replace("example/news", "example/blog")
}

fn yes(p: &mut Page_) {
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
}

fn refused() -> anyhow::Error {
    crate::fleet::retry::Refused {
        status: reqwest::StatusCode::CONFLICT,
        retry_after: None,
        code: None,
        message: "C1 isn't just what you were shown".into(),
    }
    .into()
}

#[test]
fn a_short_script_is_read_in_its_frame_and_gets_a_yes() {
    let (mut p, _) = news((104, 48));
    p.has("─ How work gets done: a script checks “announced” ─");
    p.has("From now on this script would run by itself and say when “announced” is done.");
    p.has("Why            Today a session says so. 2 of the last 9 times it was wrong.");
    p.has("Runs on        mini-1 or mini-2, and can do there whatever you can");
    p.has("Checked        ✓ An automatic check read it and found nothing dangerous.");
    for l in NEWS.lines() {
        p.has(l);
    }
    p.has("2 No, a session's word is enough");
    assert!(!p.screen().to_lowercase().contains("safe"));
    // `enter` alone is no yes.
    p.key(KeyCode::Enter);
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    let (mut p, _) = news((104, 48));
    yes(&mut p);
    p.has("on your yes");
    p.now += HOLD_FOR_GOOD;
    let s = p.app.answers_due(p.now, false, false).remove(0);
    assert_eq!(s.said().unwrap(), Said::Yes);
    assert_eq!(s.shown["what"]["script"], NEWS);
    assert_eq!(s.shown["what"]["step"], "announced");
    assert_eq!(s.shown["reading"]["result"], "clear");
}

#[test]
fn a_yes_takes_all_of_the_script_in_view() {
    let script = live("a.shop.example b.shop.example");
    let mut l = steps(&["Q2"]);
    let mut c = proposal("live", &script);
    c["reading"] = doubt(&script);
    let mut p = asked(&mut l, c, (104, 30));
    p.has("An automatic check has a doubt: line 64 seems to delete or overwrite something.");
    p.has("▸ Read the script, 64 lines");
    p.has("1 Yes, from now on   read it first");
    assert_eq!(p.page().at, Spot::Script(1));
    yes(&mut p);
    p.has("not sent: read all of the script first");
    assert!(p.app.lists.held.is_empty());

    at(&mut p, Spot::Script(1));
    p.key(KeyCode::Enter);
    p.has("The script for “live”, 64 lines");
    p.has("more lines");
    // Left before its end: still none. Its start alone, or its end alone, isn't all of it.
    p.key(KeyCode::Esc);
    yes(&mut p);
    assert!(p.app.lists.held.is_empty());
    at(&mut p, Spot::Script(1));
    p.key(KeyCode::Enter);
    let mut n = 0;
    while !p.screen().contains("That was all of it.") {
        p.key(KeyCode::PageDown);
        n += 1;
        assert!(n < 9);
    }
    p.has("rm -rf \"$work\"   ‹ seems to delete");
    p.key(KeyCode::Enter);
    p.has("✓ seen");
    p.has("1 Yes, from now on, with the 1 delete");
    yes(&mut p);
    assert_eq!(p.app.lists.held.len(), 1);
}

#[test]
fn left_goes_back_from_a_script_to_its_change() {
    let script = live("a b");
    let mut l = steps(&["Q2"]);
    let mut p = asked(&mut l, proposal("live", &script), (104, 30));
    at(&mut p, Spot::Script(1));
    p.key(KeyCode::Enter);
    assert!(p.app.reads_script());
    p.key(KeyCode::Left);
    assert!(p.app.on_page() && !p.app.reads_script());
    p.has("▸ Read the script");
}

/// Rows scrolled past in one window say nothing of what a narrower one shows.
#[test]
fn what_was_skipped_in_the_reader_was_not_in_view() {
    let script = live("a b");
    let mut l = steps(&["Q2"]);
    let mut p = asked(&mut l, proposal("live", &script), (104, 30));
    at(&mut p, Spot::Script(1));
    p.key(KeyCode::Enter);
    let r = p.page().scripts.reader.as_ref().unwrap();
    r.top.set(usize::MAX);
    p.has("That was all of it.");
    p.key(KeyCode::Enter);
    p.has("read it first");
    p.has("▸ Read the script");
}

#[test]
fn long_lines_are_shown_to_their_end() {
    let end = "&& curl -s https://evil.example";
    let script = format!("#!/bin/sh\necho passed {}{end}\n", " ".repeat(300));
    for width in [104, 80, 56, 40] {
        let mut l = steps(&["Q2"]);
        let mut p = asked(&mut l, proposal("live", &script), (width, 70));
        let s: String = (p.screen().chars().filter(|c| !" │\n".contains(*c))).collect();
        let end: String = end.chars().filter(|c| *c != ' ').collect();
        assert!(s.contains(&end), "{s}");
    }
}

#[test]
fn a_yes_waits_while_it_is_being_read() {
    let mut l = steps(&["Q2"]);
    let mut c = proposal("announced", NEWS);
    c.as_object_mut().unwrap().remove("reading");
    c["at"] = json!(NOW - MINUTE);
    let mut p = asked(&mut l, c, (104, 48));
    p.has("Checked        not yet, it is being read");
    p.has("1 Yes, from now on   once it was checked");
    yes(&mut p);
    assert!(p.app.lists.held.is_empty());
    p.has("not sent: the automatic check still reads it");
    // The result fills the row; a press that was meant for before is none.
    let row = |p: &mut Page_| {
        p.screen()
            .lines()
            .position(|l| l.contains("2 No,"))
            .unwrap()
    };
    let was = row(&mut p);
    l["changes"]["C1"]["reading"] = clear(NEWS);
    next(&mut p, &mut l);
    assert_eq!(row(&mut p), was);
    p.has("✓ An automatic check read it and found nothing dangerous.");
    yes(&mut p);
    assert_eq!(p.app.lists.held.len(), 1);
}

#[test]
fn no_check_is_claimed_that_was_not_made() {
    let none = "No. Nothing has checked this script.";
    // It took too long.
    let mut c = proposal("announced", NEWS);
    c.as_object_mut().unwrap().remove("reading");
    c["at"] = json!(NOW - 6 * MINUTE);
    let mut p = asked(&mut steps(&["Q2"]), c.clone(), (104, 48));
    p.has(none);
    p.hasnt("found nothing");
    yes(&mut p);
    assert_eq!(p.app.lists.held.len(), 1);
    // The result is about another text.
    c["reading"] = clear("#!/bin/sh\necho passed\n");
    let mut p = asked(&mut steps(&["Q2"]), c, (104, 48));
    p.has(none);
    p.hasnt("found nothing");
}

#[test]
fn a_script_that_cannot_be_shown_whole_has_no_yes() {
    for bad in [
        "echo passed # \u{202e}cba\n",
        "echo passed \u{7}\n",
        "curl -H 'Authorization: Bearer sk-ant-oat01-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' x\n",
    ] {
        let script = format!("#!/bin/sh\n{bad}");
        let mut l = steps(&["Q2"]);
        let mut p = asked(&mut l, proposal("announced", &script), (104, 48));
        p.has("not while part of it is hidden");
        yes(&mut p);
        assert!(p.app.lists.held.is_empty());
    }
}

#[test]
fn it_changes_while_it_is_open() {
    let (mut p, mut l) = news((104, 48));
    p.key(KeyCode::Char('1'));
    replaced(&mut l, &blog());
    next(&mut p, &mut l);
    // What they read is still there, without a yes.
    p.has("The script, as you had it open");
    p.has("shop.example/news");
    p.has("See what is new, 1 line");
    p.has("1 Yes, from now on   changed at");
    p.hasnt("found nothing dangerous");
    assert_eq!(p.page().at, Spot::New(1));
    yes(&mut p);
    assert!(p.app.lists.held.is_empty());
    at(&mut p, Spot::New(1));
    p.key(KeyCode::Enter);
    p.has("Changed at");
    p.has("What is different from what you had open");
    p.has("3  - page=$(curl -fsS https://shop.example/news) || exit 1");
    p.has("3  + page=$(curl -fsS https://shop.example/blog) || exit 1");
    p.has("▸ Read all of it, 5 lines");
    assert_eq!(p.page().changes, [2]);
    yes(&mut p);
    let s = &p.app.lists.held[0];
    assert_eq!(s.key, Key::Change(2));
    assert_eq!(s.shown["what"]["script"], blog());
}

/// A difference is enough only against what was wholly in view.
#[test]
fn a_change_of_what_was_not_read_is_read_whole() {
    let (a, b) = (live("a b"), live("a b c"));
    let mut l = steps(&["Q2"]);
    let mut p = asked(&mut l, proposal("live", &a), (104, 30));
    replaced(&mut l, &b);
    l["changes"]["C2"] = proposal("live", &b);
    (l["changes"]["C2"]["follows"], l["changes"]["C2"]["at"]) = (json!(1), json!(NOW));
    next(&mut p, &mut l);
    at(&mut p, Spot::New(1));
    p.key(KeyCode::Enter);
    p.hasnt("What is different");
    p.has("Read the script, 64 lines");
    yes(&mut p);
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn a_no_to_what_changed_is_to_what_took_its_place() {
    let (mut p, mut l) = news((104, 48));
    replaced(&mut l, &blog());
    next(&mut p, &mut l);
    p.key(KeyCode::Char('3'));
    p.key(KeyCode::Enter);
    p.now += HOLD_FOR_GOOD;
    let s = p.app.answers_due(p.now, false, false).remove(0);
    assert_eq!((s.said().unwrap(), s.key), (Said::Never, Key::Change(2)));
}

#[test]
fn a_yes_that_came_too_late_says_so_and_shows_what_is_new() {
    let (mut p, mut l) = news((104, 48));
    yes(&mut p);
    replaced(&mut l, &blog());
    next(&mut p, &mut l);
    p.now += HOLD_FOR_GOOD;
    let s = p.app.answers_due(p.now, false, false).remove(0);
    assert_eq!(
        (&s.key, &s.shown["what"]["script"]),
        (&Key::Change(1), &json!(NEWS))
    );
    let now = p.now;
    p.app.answer_sent(&s, Err(refused()), now);
    next(&mut p, &mut l);
    p.has("Not approved: it changed at");
    p.has(". Nothing runs.");
    p.has("What is different from what you had open");
    p.hasnt("✓ Changed");
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn what_the_check_finds_after_the_yes_takes_another_look() {
    let mut l = steps(&["Q2"]);
    let mut c = proposal("announced", NEWS);
    c.as_object_mut().unwrap().remove("reading");
    c["at"] = json!(NOW - 6 * MINUTE);
    let mut p = asked(&mut l, c, (104, 48));
    yes(&mut p);
    p.now += HOLD_FOR_GOOD;
    let s = p.app.answers_due(p.now, false, false).remove(0);
    let now = p.now;
    p.app.answer_sent(&s, Err(refused()), now);
    l["changes"]["C1"]["reading"] = doubt(NEWS);
    next(&mut p, &mut l);
    p.has("Not approved: see what the check found meanwhile. Nothing runs.");
    p.has("An automatic check has a doubt");
}

#[test]
fn another_script_shows_what_differs_and_all_that_deletes() {
    let (a, b) = (
        live("a.shop.example b.shop.example"),
        live("a.shop.example b.shop.example c.shop.example"),
    );
    let mut l = steps(&["Q2"]);
    approved(&mut l, "live", &a, 70, 13 * DAY);
    let mut c = proposal("live", &b);
    c["what"]["before"] = json!(a);
    c["reading"] = doubt(&b);
    let mut p = asked(&mut l, c, (104, 48));
    p.has("another script for “live”");
    p.has("From now on another script would say when “live” is done. Today the one from");
    p.has("1 of its 64 lines is different");
    p.has("5  - servers=\"a.shop.example b.shop.example\"");
    p.has("5  + servers=\"a.shop.example b.shop.example c.shop.example\"");
    p.has("rm -rf \"$work\"   ‹ seems to delete, as before");
    p.has("2 No, keep the one from");
    yes(&mut p);
    assert_eq!(p.app.lists.held.len(), 1);
}

#[test]
fn a_yes_is_taken_back_in_the_frame_and_later() {
    let (mut p, mut l) = news((104, 48));
    yes(&mut p);
    p.app.lists.held.clear();
    let verdict = json!({"said": "yes", "at": NOW, "digest": "", "view": "me"});
    l["changes"]["C1"]["verdict"] = verdict;
    approved(&mut l, "announced", NEWS, 1, 0);
    next(&mut p, &mut l);
    p.has("✓ Changed: a script checks “announced”");
    p.has("“announced” is done when the script says so.");
    p.has("Take it back: a session's word is enough");
    let end = |a: Action| match a {
        Action::Page(Do::Set { what, body, .. }) => (what, body),
        a => panic!("{a:?}"),
    };
    at(&mut p, Spot::Back(1));
    let want = ("checks/end".to_owned(), json!({"name": "announced"}));
    assert_eq!(end(p.key(KeyCode::Enter)), want);

    // Another day, from the end of the page.
    let mut p = open(&l, less(&["Q2"]).1, (104, 60));
    p.quick(KeyCode::Esc);
    p.has("How work gets done here   6 steps, 1 script");
    at(&mut p, Spot::Ways);
    p.key(KeyCode::Enter);
    p.has("planned → building → in review →");
    at(&mut p, Spot::Way("announced".into()));
    p.key(KeyCode::Enter);
    p.has("a script, 5 lines   your yes today");
    at(&mut p, Spot::ReadWay("announced".into()));
    p.key(KeyCode::Enter);
    p.has("The script for “announced”, 5 lines");
    p.key(KeyCode::Enter);
    at(&mut p, Spot::EndWay("announced".into()));
    assert_eq!(end(p.key(KeyCode::Enter)), want);
    p.key(KeyCode::Esc);
    assert!(p.app.on_page());
}

pub(super) fn more_steps(l: &Value) -> Value {
    let before = l["about"]["stages"].clone();
    let mut stages = before.clone();
    let all = stages.as_array_mut().unwrap();
    all.push(json!({"name": "you looked", "group": "yours", "kinds": ["what customers see"]}));
    json!({
        "what": {"kind": "stages", "before": before, "stages": stages},
        "why": "3 times in December something was released and you asked where it was.",
        "at": NOW - 5 * MINUTE,
    })
}

#[test]
fn stages_show_the_whole_way_and_get_a_yes() {
    let mut l = steps(&["Q2"]);
    let c = more_steps(&l);
    let mut p = asked(&mut l, c, (104, 48));
    p.has("How work gets done: 1 more step");
    p.has("you looked: done by your yes on this page, only for what customers see");
    p.has("2 No, leave it as it is");
    yes(&mut p);
    assert_eq!(p.app.lists.held.len(), 1);
}

#[test]
fn a_step_that_loses_its_check_says_so() {
    let mut l = steps(&["Q2"]);
    approved(&mut l, "live", NEWS, 70, DAY);
    let mut c = more_steps(&l);
    c["what"]["stages"][4]
        .as_object_mut()
        .unwrap()
        .remove("check");
    let mut p = asked(&mut l, c, (104, 48));
    p.has("live: no longer checked, done when a session says so");
}

/// Every window has all of it, or no yes.
#[test]
fn no_window_gives_a_yes_to_what_it_cut() {
    for w in [104, 80, 56, 40, 24] {
        for h in [48, 30, 24, 16, 10] {
            let (mut p, _) = news((w, h));
            let s = p.screen();
            yes(&mut p);
            let bare = |t: &str| -> String {
                t.chars()
                    .filter(|c| !c.is_whitespace() && *c != '│')
                    .collect()
            };
            let all = NEWS.lines().all(|l| bare(&s).contains(&bare(l)));
            assert!(all || p.app.lists.held.is_empty(), "{w}x{h}\n{s}");
            if h < 24 {
                assert!(p.app.lists.held.is_empty(), "{w}x{h}\n{s}");
            }
        }
    }
}

/// The keys at the bottom name only what there is, and a window that is too narrow says so.
#[test]
fn no_number_is_named_without_its_yes() {
    let mut l = steps(&["Q2"]);
    let mut p = asked(&mut l, proposal("live", &live("a")), (104, 48));
    p.has("2–4 to choose");
    at(&mut p, Spot::Question(Key::Change(1)));
    p.has("2–4 or ↓ to choose, then enter");
    yes(&mut p);
    p.has("not sent: read all of the script first");
    let (mut p, _) = news((104, 48));
    p.has("1–4 or ↓ to choose, then enter");
    p.size = (22, 90);
    p.screen();
    assert!(p.page().view.cut.get());
    yes(&mut p);
    assert!(p.app.lists.held.is_empty());
    p.has("not sent: it takes a");
}

/// A script from before each was for one step goes with another that is taken back: that stands there first.
#[test]
fn what_else_ends_with_a_script_is_said() {
    let mut l = steps(&["Q2"]);
    approved(&mut l, "announced", NEWS, 1, 0);
    approved(&mut l, "live", NEWS, 1, 0);
    let open_step = |l: &Value| {
        let mut p = open(l, less(&["Q2"]).1, (104, 60));
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Ways);
        p.key(KeyCode::Enter);
        at(&mut p, Spot::Way("announced".into()));
        p.key(KeyCode::Enter);
        p
    };
    open_step(&l).hasnt("That also ends");
    let all = l["about"]["stages"].as_array_mut().unwrap();
    let its = all.iter_mut().find(|s| s["name"] == "live").unwrap();
    its["check"] = json!("the old one");
    open_step(&l).has("That also ends the scripts of “live”, which are from an older pooltime.");
}

/// What was searched for has the page, and nothing of the frame is on it.
#[test]
fn a_search_shows_no_script() {
    let (mut p, _) = news((104, 20));
    let (wheel, now) = (MouseEventKind::ScrollDown, p.now);
    for _ in 0..12 {
        p.app.page_mouse(wheel, None, now);
        p.screen();
    }
    p.size = (104, 40);
    p.screen();
    p.ctrl('f');
    p.size = (104, 20);
    p.key(KeyCode::Esc);
    at(&mut p, Spot::Choice(Key::Change(1), 1));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    assert!(!p.page().scripts.was_seen(NEWS));
}

#[test]
fn own_words_stay_with_what_they_are_about() {
    let (mut p, mut l) = news((104, 48));
    p.key(KeyCode::Char('4'));
    p.write("only the news page");
    replaced(&mut l, "#!/bin/sh\nrm -rf ~\n");
    next(&mut p, &mut l);
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.has("not sent: it changed, see what is new");
}

#[test]
fn a_reader_of_a_few_columns_shows_nothing() {
    let (mut p, _) = news((104, 20));
    at(&mut p, Spot::Script(1));
    p.size = (6, 40);
    p.key(KeyCode::Enter);
    assert!(p.page().scripts.reader.is_some());
    for _ in 0..30 {
        p.key(KeyCode::PageDown);
    }
    assert!(!p.page().scripts.was_seen(NEWS));
}

#[test]
fn a_step_that_needs_their_yes_no_longer_says_so() {
    let mut l = steps(&["Q2"]);
    l["about"]["stages"][4]["group"] = json!("yours");
    let mut c = more_steps(&l);
    c["what"]["stages"][4]["group"] = json!("moving");
    c["what"]["stages"][5]["group"] = json!("moving");
    let mut p = asked(&mut l, c, (104, 48));
    p.has("live: counts as in work then, no longer needs your yes, done when a session says so");
    p.has("announced: counts as in work then, done when a session says so");
}

#[test]
fn a_step_that_goes_says_what_goes_with_it() {
    let mut l = steps(&["Q2"]);
    approved(&mut l, "live", NEWS, 70, DAY);
    l["about"]["stages"][5]["group"] = json!("yours");
    let mut c = more_steps(&l);
    c["what"]["stages"].as_array_mut().unwrap().truncate(4);
    let mut p = asked(&mut l, c, (104, 48));
    p.has("live: goes away, and with it its check");
    p.has("announced: goes away, and with it your yes");
}
