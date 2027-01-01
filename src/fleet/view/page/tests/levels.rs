//! What the assistant decides by itself: a change of it, what it decided, and all of it.

use super::shots::{less, open};
use super::*;
use crate::fleet::list::levels::{Area, Level};

/// The day with only the questions `keep`, as a server that knows levels has it.
pub(super) fn shop(keep: &[&str]) -> Value {
    let (mut l, _) = less(keep);
    let offered = |a: Area| -> Vec<Value> {
        let all = Level::ALL.into_iter();
        let one = |l| Some(json!({"level": l, "does": a.does(l)?, "brief": a.brief(l)?}));
        all.filter_map(one).collect()
    };
    let areas = Area::ALL.map(|a| json!({"area": a, "offered": offered(a)}));
    l["areas"] = json!(areas);
    l["about"]["left_at"] = json!(NOW - 14 * HOUR);
    l["about"]["moves"] = json!([]);
    l["changes"] = json!({});
    l["rules"] = json!({});
    l["decisions"] = json!({});
    l
}

fn does(a: Area, l: Level) -> &'static str {
    a.does(l).unwrap()
}

pub(super) fn change() -> Value {
    json!({
        "what": {"kind": "level", "area": "release", "from": "ask", "to": "some",
            "today": does(Area::Release, Level::Ask), "then": does(Area::Release, Level::Some)},
        "counted": {"answers": 12, "plain": 11},
        "examples": [
            {"question": 91, "text": "Release now? 2 fixes", "said": "Yes", "after": MINUTE,
             "plain": true, "would": "would be out at once"},
            {"question": 92, "text": "Release now? Address step", "said": "Yes, but on monday",
             "after": 3 * MINUTE, "plain": false, "would": "would still ask you"}],
        "at": NOW - 5 * MINUTE,
    })
}

pub(super) fn rule_change() -> Value {
    json!({
        "what": {"kind": "rule", "area": "merge", "level": "some",
            "today": "It merges fixes. A newer library it asks you about.",
            "text": "a newer version of a library is a fix"},
        "counted": {"answers": 6, "plain": 6, "others": 2},
        "examples": [
            {"question": 91, "text": "Merge the newer date library?", "said": "Yes", "after": MINUTE,
             "plain": true, "would": "would be merged at once"}],
        "at": NOW - 5 * MINUTE,
    })
}

/// Two rules, some levels, and what was decided by them.
pub(super) fn decided(l: &mut Value) {
    l["about"]["moves"] = json!([
        {"area": "merge", "from": "ask", "to": "some", "at": NOW - 28 * DAY, "by": "owner"},
        {"area": "release", "from": "ask", "to": "some", "at": NOW - 5 * HOUR, "by": "yes"}]);
    l["rules"] = json!({
        "L1": {"area": "merge", "text": "a newer version of a library is a fix",
            "since": NOW - 13 * DAY, "change": 71},
        "L2": {"area": "merge", "text": "nothing is merged on a Friday evening",
            "since": NOW - 20 * DAY}});
    let one = |what: &str, why: &str, area: &str, ago: u64| {
        json!({"what": what, "why": why, "areas": {area: "some"}, "at": NOW - ago,
            "gone_at": NOW - ago, "undo": "a new release without the 3 fixes"})
    };
    let mut library = one(
        "Merged #251, a newer date library",
        "its checks are green",
        "merge",
        4 * HOUR,
    );
    library["rule"] = json!(1);
    library["undo"] = json!("#251 is taken out again by a pull request");
    let mut all = json!({
        "D1": one("Released 2.5: 3 fixes", "only fixes", "release", 3 * HOUR),
        "D2": library,
        "D3": one("Merged #249, a night job that failed", "a fix", "merge", 26 * HOUR),
        "D4": one("Merged #240, a wrong total", "a fix", "merge", 50 * HOUR),
        "D5": one("Merged #236, order mails went out twice", "a fix", "merge", 70 * HOUR),
        "D6": one("Removed the session “search”", "it was done", "cleanup", 60 * HOUR),
    });
    all["D4"]["undone_at"] = json!(NOW - 49 * HOUR);
    l["decisions"] = all;
    l["changes"]["C70"] = json!({
        "what": {"kind": "level", "area": "cleanup", "from": "some", "to": "all",
            "today": does(Area::Cleanup, Level::Some), "then": does(Area::Cleanup, Level::All)},
        "at": NOW - 9 * DAY,
        "verdict": {"said": "never", "at": NOW - 9 * DAY, "digest": "", "view": "me"}});
}

pub(super) fn at(p: &mut Page_, spot: Spot) {
    p.app.lists.page.as_mut().unwrap().at = spot;
    p.screen();
}

/// A page with one change, closed, and its cursor on that.
fn proposed(size: (u16, u16)) -> (Page_, Value) {
    let mut l = shop(&["Q2", "Q7"]);
    l["changes"]["C1"] = change();
    let mut p = open(&l, less(&["Q2", "Q7"]).1, size);
    p.quick(KeyCode::Esc);
    at(&mut p, Spot::Question(Key::Change(1)));
    (p, l)
}

fn sent(p: &mut Page_) -> Vec<Send> {
    p.app.answers_due(p.now, false, false)
}

#[track_caller]
fn set(a: Action) -> (String, Value) {
    match a {
        Action::Page(Do::Set { what, body, .. }) => (what, body),
        a => panic!("nothing is set: {a:?}"),
    }
}

#[test]
fn a_change_stands_apart_and_never_opens_by_itself() {
    let mut l = shop(&["Q7"]);
    l["changes"]["C1"] = change();
    let mut p = open(&l, less(&["Q7"]).1, (104, 40));
    p.has("2 to answer");
    p.has(" ? May it decide more by itself? Releases: “ask about some” instead of “ask me”");
    // The last question is answered: nothing opens.
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert_eq!(p.page().open, None);
    p.hasnt("Yes, from now on");
    // Nor where nothing else waits; the cursor is there.
    let mut l = shop(&[]);
    l["changes"]["C1"] = change();
    let p = open(&l, less(&[]).1, (104, 40));
    assert_eq!(p.page().open, None);
    assert_eq!(p.page().at, Spot::Question(Key::Change(1)));
}

#[test]
fn a_yes_takes_a_press_and_goes_after_ten_seconds() {
    let (mut p, _) = proposed((104, 40));
    p.key(KeyCode::Enter);
    p.has("╭─ What it decides: Releases ─");
    p.has("11 of 12 times you said yes to it and changed nothing. For example:");
    // `enter` alone does nothing, nor does one that comes too soon.
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    let (mut p, _) = proposed((104, 40));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Char('1'));
    p.quick(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.has("not sent: enter again");
    p.key(KeyCode::Enter);
    p.has("starts in 10s, on your yes");
    p.hasnt("Changed");
    // A stray `enter` on it takes nothing back.
    p.quick(KeyCode::Enter);
    p.now += Duration::from_secs(9);
    assert!(sent(&mut p).is_empty());
    p.now += Duration::from_secs(1);
    let s = sent(&mut p).remove(0);
    assert_eq!(s.said().unwrap(), crate::fleet::list::levels::Said::Yes);
    assert_eq!(s.shown["what"]["to"], "some");
}

#[test]
fn a_yes_is_taken_back_before_and_after() {
    let (mut p, mut l) = proposed((104, 40));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Back(1));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.has("3 to answer");

    l["changes"]["C1"]["verdict"] = json!({"said": "yes", "at": NOW, "digest": "", "view": "me"});
    l["about"]["moves"] = json!([
        {"area": "release", "from": "ask", "to": "some", "at": NOW, "by": "yes", "change": 1}]);
    l["rev"] = json!(6);
    p.come(&l);
    p.has("✓ Changed: Releases");
    p.has("Take it back: ask me before every release");
    // What they did here they needn't be told.
    p.hasnt("⇄");
    at(&mut p, Spot::Back(1));
    let (what, body) = set(p.key(KeyCode::Enter));
    assert_eq!(
        (what.as_str(), body),
        ("levels", json!({"area": "release", "level": "ask"}))
    );
    // Once it is so, the frame is gone.
    l["about"]["moves"].as_array_mut().unwrap().push(
        json!({"area": "release", "from": "some", "to": "ask", "at": NOW + 1, "by": "owner"}),
    );
    l["rev"] = json!(7);
    p.come(&l);
    p.hasnt("✓ Changed");
    p.has("your yes, and changed again since");
}

#[test]
fn a_yes_that_may_have_arrived_is_not_taken_back_unseen() {
    let (mut p, _) = proposed((104, 40));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.now += HOLD_FOR_GOOD;
    let mut s = sent(&mut p).remove(0);
    s.tried = Some(p.now);
    let now = p.now;
    p.app
        .answer_sent(&s, Err(anyhow::anyhow!("no answer")), now);
    p.has("not confirmed yet, tried again");
    p.hasnt("Take it back");
}

#[test]
fn no_and_own_words_go_as_they_are() {
    use crate::fleet::list::levels::Said;
    for (n, said) in [('2', Said::No), ('3', Said::Never)] {
        let (mut p, _) = proposed((104, 40));
        p.key(KeyCode::Enter);
        p.key(KeyCode::Char(n));
        p.key(KeyCode::Enter);
        p.has("enter to change it");
        p.now += HOLD;
        assert_eq!(sent(&mut p).remove(0).said().unwrap(), said);
    }
    let (mut p, _) = proposed((104, 40));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('4'));
    p.write("only on workdays");
    p.key(KeyCode::Enter);
    p.now += HOLD;
    let s = sent(&mut p).remove(0);
    assert_eq!(
        (s.said().unwrap(), s.words.as_deref()),
        (Said::Words, Some("only on workdays"))
    );
    // Refused, it is said, and the words are still there.
    let no = crate::fleet::retry::Refused {
        status: reqwest::StatusCode::CONFLICT,
        retry_after: None,
        code: None,
        message: "C1 is over".into(),
    };
    let now = p.now;
    p.app.answer_sent(&s, Err(no.into()), now);
    p.has("Your answer was not taken: C1 is over.");
}

#[test]
fn a_yes_in_a_small_window_takes_all_of_it_seen() {
    let (_, mut l) = proposed((56, 16));
    l["changes"]["C1"]["why"] =
        json!("you said yes to it each time and changed nothing. ".repeat(12));
    let small = || {
        let mut p = open(&l, less(&["Q2", "Q7"]).1, (56, 16));
        p.quick(KeyCode::Esc);
        at(&mut p, Spot::Question(Key::Change(1)));
        p
    };
    let mut p = small();
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.has("not sent: go through all of it first");
    assert!(p.app.lists.held.is_empty());
    at(&mut p, Spot::Question(Key::Change(1)));
    let mut steps = 0;
    while p.page().at != Spot::Choice(Key::Change(1), 1) {
        p.quick(KeyCode::Down);
        steps += 1;
        assert!(steps < 20);
    }
    p.key(KeyCode::Enter);
    assert_eq!(p.app.lists.held.len(), 1);
    // A no takes nothing of the kind.
    let mut p = small();
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    assert_eq!(p.app.lists.held.len(), 1);
}

#[test]
fn what_it_cannot_show_is_left_out() {
    let mut l = shop(&["Q7"]);
    l["changes"] = json!({
        "C1": {"what": {"kind": "stages", "before": [], "stages": [
            {"name": "live", "group": "done", "of tomorrow": 1}]}, "at": NOW},
        "C2": {"what": {"kind": "check", "name": "live", "does": "x", "script": "x"}, "at": NOW},
        "C3": {"what": {"kind": "of tomorrow"}, "at": NOW}});
    let mut p = open(&l, less(&["Q7"]).1, (104, 40));
    p.hasnt("change ·");
    p.hasnt("⇄");
    assert!(p.page().changes.is_empty());
    p.has("! 2 changes that wait for you can't be shown here: update pooltime, or have it proposed again.");
    // A server that knows no levels.
    let (l, f) = less(&["Q7"]);
    let mut p = open(&l, f, (104, 60));
    p.ctrl('x');
    p.has("Nothing yet: it asks you.");
}

/// The assistant's own page, with Merging open and the cursor on its level.
fn merging() -> (Page_, Value) {
    let mut l = shop(&[]);
    decided(&mut l);
    let mut p = open(&l, less(&[]).1, (104, 40));
    p.ctrl('x');
    p.key(KeyCode::Enter);
    (p, l)
}

#[test]
fn a_level_is_set_as_it_was_shown() {
    let (mut p, _) = merging();
    p.has("▾ Merging          ●●○ ask about some  merges fixes, once all checks are green");
    p.has("▸ You said never to suggest  1   raising Cleaning up to “don't ask”");
    // The cursor is on what it is at: `enter` changes nothing, and that is said.
    assert_eq!(p.page().at, Spot::Level(Area::Merge, Level::Some));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("Nothing changed: Merging stays at “ask about some”.");
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Char('3'));
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    let (what, body) = set(p.key(KeyCode::Enter));
    let want = json!({"area": "merge", "level": "all", "from": "some",
        "does": does(Area::Merge, Level::All)});
    assert_eq!((what.as_str(), body), ("levels", want));
    let now = p.now;
    p.app
        .page_told(Some("Not changed: look at it again.".into()), now);
    p.has("Not changed: look at it again.");
}

#[test]
fn money_takes_a_limit() {
    let (mut p, _) = merging();
    at(&mut p, Spot::Area(Area::Money));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Down);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("type the limit first");
    p.write("120 €");
    assert_eq!(p.page().at, Spot::Level(Area::Money, Level::All));
    let (_, body) = set(p.key(KeyCode::Enter));
    assert_eq!(
        (&body["limit"], &body["from"]),
        (&json!("120 €"), &json!("ask"))
    );
}

#[test]
fn a_rule_is_written_and_removed() {
    let (mut p, mut l) = merging();
    at(&mut p, Spot::HowTo(Area::Merge));
    // A number is text here.
    p.write("2 reviews for the checkout");
    let (what, body) = set(p.key(KeyCode::Enter));
    let want = json!({"area": "merge", "text": "2 reviews for the checkout"});
    assert_eq!((what.as_str(), body), ("rules", want));
    // It stands there until the list has it.
    p.has("2 reviews for the checkout");
    l["rules"]["L3"] = json!({"area": "merge", "text": "2 reviews for the checkout", "since": NOW});
    l["rev"] = json!(6);
    p.come(&l);
    p.has("Tell the assistant how to decide here");
    p.has("Your rules       3   ");
    at(&mut p, Spot::Fold(Fold::Rules));
    p.key(KeyCode::Enter);
    p.has("Merging: 2 reviews for the checkout   your words, today");
    at(&mut p, Spot::Rule(1));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Down);
    let (what, body) = set(p.key(KeyCode::Enter));
    assert_eq!((what.as_str(), body), ("rules/L1/end", Value::Null));
    assert_eq!(p.page().at, Spot::Fold(Fold::Rules));
}

#[test]
fn undoing_says_first_what_it_takes() {
    let mut l = shop(&[]);
    decided(&mut l);
    let mut p = open(&l, less(&[]).1, (104, 40));
    p.has("▸ it decided without you  2   ");
    // What they set themselves stands on its own page.
    p.hasnt("your yes,");
    at(&mut p, Spot::Fold(Fold::Decided));
    p.key(KeyCode::Enter);
    at(&mut p, Spot::Decision(2));
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Down);
    assert_eq!(p.page().at, Spot::Undo(2));
    p.key(KeyCode::Enter);
    let s = p.screen().split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        s.contains("To undo it: #251 is taken out again by a pull request."),
        "{s}"
    );
    assert!(s.contains("Merging goes to “ask me”."), "{s}");
    assert!(
        s.contains("The rule “a newer version of a library is a fix” ends."),
        "{s}"
    );
    // The cursor is on keeping it.
    assert_eq!(p.page().at, Spot::UndoNo(2));
    p.quick(KeyCode::Char('1'));
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    let (what, _) = set(p.key(KeyCode::Enter));
    assert_eq!(what, "decisions/D2/undo");
    // One that can't be taken back is only asked about again.
    l["decisions"]["D1"]["undo"] = json!(null);
    l["rev"] = json!(6);
    p.come(&l);
    at(&mut p, Spot::Decision(1));
    p.key(KeyCode::Enter);
    p.hasnt("Undo it…");
    p.quick(KeyCode::Down);
    let (what, body) = set(p.key(KeyCode::Enter));
    assert_eq!(
        (what.as_str(), body),
        ("levels", json!({"area": "release", "level": "ask"}))
    );
}

#[test]
fn what_cannot_be_undone_is_said_openly_with_a_no() {
    let mut l = shop(&["Q7"]);
    l["decisions"]["D9"] = json!({
        "what": "Delete the 340 test orders", "why": "none was paid",
        "areas": {"irreversible": "all"}, "at": NOW - HOUR, "not_before": NOW + 23 * HOUR});
    let mut p = open(&l, less(&["Q7"]).1, (104, 40));
    p.has("! Delete the 340 test orders");
    p.has("in 23h unless you say no");
    p.has("2 to answer");
    at(&mut p, Spot::Decision(9));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    let (what, _) = set(p.key(KeyCode::Enter));
    assert_eq!(what, "decisions/D9/undo");
}

#[test]
fn esc_and_left_go_back_a_step_at_a_time() {
    for back in [KeyCode::Esc, KeyCode::Left] {
        let (mut p, _) = merging();
        p.key(back);
        assert_eq!(p.page().at, Spot::Area(Area::Merge));
        p.has("Nothing changed: Merging stays at “ask about some”.");
        // What it decided is closed before its area is.
        p.key(KeyCode::Enter);
        at(&mut p, Spot::Decision(2));
        p.key(KeyCode::Enter);
        p.has("Why: its checks are green");
        p.key(back);
        p.hasnt("Why: ");
        assert_eq!(p.page().at, Spot::Decision(2));
        p.key(back);
        assert_eq!(p.page().at, Spot::Area(Area::Merge));
        p.hasnt("Nothing changed");
        // And then its own page, back to the list.
        assert!(p.page().behind.is_some());
        p.key(back);
        assert!(p.app.on_page() && p.page().behind.is_none());
        p.key(back);
        assert!(!p.app.on_page());
    }
}

/// On the line for a rule, a wish that waits in the field is neither cleared nor in the way: the area closes, as
/// the bottom line says.
#[test]
fn a_wish_in_the_field_outlives_the_way_back_from_a_rule() {
    for back in [KeyCode::Esc, KeyCode::Left] {
        let (mut p, _) = merging();
        p.write("a wish");
        at(&mut p, Spot::HowTo(Area::Merge));
        assert_eq!(p.page().esc_says().0, "← or esc closes it");
        p.quick(back);
        assert_eq!(p.page().at, Spot::Area(Area::Merge), "{back:?}");
        p.quick(back);
        assert_eq!(p.page().words.field.text, "a wish", "{back:?}");
    }
}

/// Words for the assistant, sent or cleared, leave nothing behind them that a second `enter` does.
#[test]
fn an_enter_after_words_sets_nothing() {
    let levels = || {
        let (mut p, _) = merging();
        p.key(KeyCode::Down);
        assert_eq!(p.page().at, Spot::Level(Area::Merge, Level::All));
        p
    };
    let mut p = levels();
    p.write("what does this mean?");
    assert!(matches!(
        p.key(KeyCode::Enter),
        Action::Page(Do::Say { .. })
    ));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    let mut p = levels();
    p.write("x");
    p.key(KeyCode::Backspace);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    let mut p = levels();
    p.write("x");
    p.ctrl('c');
    assert_eq!(p.key(KeyCode::Enter), Action::None);

    let (mut p, _) = proposed((104, 40));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Char('x'));
    at(&mut p, Spot::Choice(Key::Change(1), 1));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn choices_close_when_the_level_changes_under_them() {
    let (mut p, mut l) = merging();
    assert_eq!(p.page().at, Spot::Level(Area::Merge, Level::Some));
    l["about"]["moves"].as_array_mut().unwrap().push(json!(
        {"area": "merge", "from": "some", "to": "ask", "at": NOW, "by": "assistant", "why": "x"}));
    l["rev"] = json!(6);
    p.come(&l);
    assert_eq!(p.page().at, Spot::Area(Area::Merge));
    p.hasnt("Nothing changed");
    // It only opens them anew.
    assert_eq!(p.key(KeyCode::Enter), Action::None);
}

#[test]
fn a_click_on_a_level_only_goes_there() {
    let (mut p, _) = merging();
    p.now += Duration::from_secs(2);
    let left = MouseEventKind::Down(MouseButton::Left);
    let spot = Spot::Level(Area::Merge, Level::All);
    let now = p.now;
    assert_eq!(
        p.app.page_mouse(left, Some(spot.clone()), now),
        Action::None
    );
    assert_eq!(p.page().at, spot);
}

#[test]
fn a_limit_is_only_what_is_typed_or_pasted() {
    let (mut p, mut l) = merging();
    l["about"]["moves"].as_array_mut().unwrap().push(json!(
        {"area": "money", "from": "ask", "to": "all", "at": NOW, "by": "owner",
         "limit": {"amount": 50, "unit": "€"}}));
    l["rev"] = json!(6);
    p.come(&l);
    at(&mut p, Spot::Area(Area::Money));
    p.key(KeyCode::Enter);
    p.has("now 50 €: type another limit");
    p.write("1");
    let now = p.now;
    p.app.page_paste("60 €", now);
    let (_, body) = set(p.key(KeyCode::Enter));
    assert_eq!(body["limit"], "160 €");
}

/// The assistant writes it, so nothing of it may be cut: also not where letters are two columns wide.
#[test]
fn all_of_what_a_yes_is_to_is_shown() {
    let rule = "漢".repeat(70) + "終";
    for width in [104, 80, 56, 40] {
        let mut l = shop(&[]);
        l["changes"]["C1"] = rule_change();
        l["changes"]["C1"]["what"]["text"] = json!(rule);
        let mut p = open(&l, less(&[]).1, (width, 60));
        p.key(KeyCode::Enter);
        let s = p.screen().replace('│', " ");
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(s.matches('漢').count(), 70, "{s}");
        assert!(
            s.contains('終') && s.contains("A newer library it asks you about."),
            "{s}"
        );
    }
    let what = "Delete the old customer table and all that hangs on it for good";
    let mut l = shop(&[]);
    l["decisions"]["D9"] = json!({"what": what, "why": "nobody reads it.",
        "areas": {"irreversible": "all"}, "at": NOW - HOUR, "not_before": NOW + 23 * HOUR});
    let mut p = open(&l, less(&[]).1, (56, 40));
    p.hasnt("Nothing waits for you");
    at(&mut p, Spot::Decision(9));
    p.key(KeyCode::Enter);
    let s = p.screen().split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        s.contains(&format!("{what} Why: nobody reads it. It can't be undone.")),
        "{s}"
    );
}

#[test]
fn no_yes_goes_to_what_was_cut() {
    let rule = "❤️".repeat(50) + "NEVER" + &"❤️".repeat(20);
    for width in [104, 80, 56, 30, 20] {
        let mut l = shop(&[]);
        l["changes"]["C1"] = rule_change();
        l["changes"]["C1"]["what"]["text"] = json!(rule);
        let mut p = open(&l, less(&[]).1, (width, 90));
        p.key(KeyCode::Enter);
        let s = p.screen();
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Enter);
        let all: String = s.chars().filter(|c| c.is_ascii_uppercase()).collect();
        assert!(all.contains("NEVER") || p.app.lists.held.is_empty(), "{s}");
        assert!(width < 56 || all.contains("NEVER"), "{s}");
    }
}

#[test]
fn a_number_taken_back_chooses_nothing() {
    let (mut p, _) = merging();
    p.key(KeyCode::Char('3'));
    assert_eq!(p.page().at, Spot::Level(Area::Merge, Level::All));
    p.key(KeyCode::Backspace);
    assert_eq!(p.page().at, Spot::Level(Area::Merge, Level::Some));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
}
