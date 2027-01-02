//! What a session waits for is on the page whole, and answered there.

use pooltime_plugin::{AskingMessage, LastMessage, OpenQuestion, Peek, Shown};

use super::asked::{able, ask, at_dialog, goes_on, of};
use super::drawn::shown;
use super::shots::{html, less};
use super::*;
use crate::fleet::after::After;
use crate::fleet::plan;
use crate::fleet::proto::{FlagSource, MoveStep, Moving, NeedsYou, OpenPlan};

const SALE: &str = "s-sale";
/// What a session wrote: so much of it that only its end stands there at first.
const BANNERS: &str = "\
I drew three banners for the sale.

What is the same on all of them:
- the new price, with the old one crossed out
- the last day of the sale
- a link to everything that is cheaper
- room for the two other languages of the shop
- no text inside the picture itself

All three are done: 1200 wide, with the new price, and easy to read on a phone. The green one is the \
calmest. The photo takes longest to load.

Which of the three banners goes on the start page?

1. The **red** one
2. The green one
3. The one with a photo";
const WHICH: &str = "Which of the three banners goes on the start page?";

/// [`able`], with all that an answer without a dialog takes too.
fn full() -> Snapshot {
    let mut f = able();
    let more = ["reply_once", "reply_after"].map(str::to_owned);
    f.server_capabilities.extend(more.clone());
    f.machines[0].capabilities.extend(more);
    f.machines[0].capabilities.push("peek".into());
    f
}

const PLAN: &str = "\
1. Make each product picture in three sizes
2. Phones get the small one
3. Tablets get the middle one
4. Everything else gets the large one
5. The old pictures stay until all of them are made
6. A script makes the sizes of new pictures
7. It runs when somebody adds a product
8. Pictures that are too small stay as they are
9. The pages say which sizes there are
10. The browser takes the one that fits
11. The tests look at a phone and at a large screen
12. Measure the start page before and after
13. Write down how to add another size
14. Remove the old pictures a week later";

/// The list without questions of its own, with `f`.
fn page(f: Snapshot, size: (u16, u16)) -> Page_ {
    let (l, _) = less(&[]);
    let mut p = shown(&l, f, size);
    p.app.page_begin(p.now);
    p.screen();
    p
}

/// It only wrote what it wants to know; nobody else answers that.
fn in_text(f: &mut Snapshot, name: &str) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Idle));
    i.needs = Some("answer the question about the pictures".into());
    i.detail = None;
    i.started_at = Some(NOW - 7 * HOUR);
}

fn flagged(f: &mut Snapshot, name: &str, what: &str) {
    let i = &mut of(f, name).info;
    i.needs_you = Some(NeedsYou {
        what: what.into(),
        source: FlagSource::Agent,
        since: NOW - 2 * HOUR,
        ..NeedsYou::default()
    });
}

fn at_a_prompt(f: &mut Snapshot, name: &str) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    i.waiting_for = Some("permission prompt".into());
    i.needs = Some("approve Bash: npm install sharp".into());
    i.started_at = Some(NOW - 40 * MINUTE);
}

fn at_a_plan(f: &mut Snapshot, name: &str) {
    at_a_prompt(f, name);
    of(f, name).info.plan = Some(OpenPlan {
        id: "p1".into(),
        text: PLAN.into(),
        cut: false,
    });
}

/// What the machine says of a session whose last message is `text`.
fn said(id: &str, text: &str, pictures: &[(&str, &str)]) -> Peek {
    let one = |(label, path): &(&str, &str)| Shown {
        label: (*label).into(),
        target: (*path).into(),
        from: "message".into(),
        ..Shown::default()
    };
    Peek {
        last: Some(LastMessage {
            id: id.into(),
            text: text.into(),
            shown: pictures.iter().map(one).collect(),
        }),
        last_user_at: Some(NOW - 8 * HOUR),
        transcript: true,
        ..Peek::default()
    }
}

fn banners() -> Peek {
    let all = [
        ("red", "/w/red.png"),
        ("green", "/w/green.png"),
        ("with a photo", "/w/photo.png"),
    ];
    said("m1", BANNERS, &all)
}

impl Page_ {
    /// What the open one wrote is asked for, once, and this is it.
    fn wrote(&mut self, peek: Peek) -> Key {
        let key = self.app.need_wanted(self.now).expect("it is asked for");
        assert_eq!(self.app.need_wanted(self.now), None, "once");
        self.app.need_read(&key, Ok(peek), self.now);
        self.now = self.now.max(Instant::now());
        self.screen();
        key
    }

    fn sent(&mut self) -> Send {
        let t = self.now;
        let mut all = self.app.answers_due(t, false, false);
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    fn way(&mut self) -> (Send, Way) {
        let s = self.sent();
        let way = s.reply.as_ref().unwrap().way.clone();
        (s, way)
    }
}

/// The page with the question about the banners, read.
fn asked() -> (Page_, Snapshot, Key) {
    let mut f = full();
    in_text(&mut f, "sale");
    let mut p = page(f.clone(), (80, 30));
    p.has("reading what it wrote…");
    let key = p.wrote(banners());
    (p, f, key)
}

fn refused(status: u16, code: &str) -> anyhow::Error {
    retry::Refused {
        status: reqwest::StatusCode::from_u16(status).unwrap(),
        retry_after: None,
        message: "the session has moved on".into(),
        code: Some(code.into()),
    }
    .into()
}

// A question in a session's text.

#[test]
fn a_question_in_text_is_there_whole_and_answered_there() {
    let (mut p, mut f, key) = asked();
    let want = "\
 ? Which of the three banners goes on the start page?                 sale    7h
 ❯ ▸ Show all it wrote, 9 more lines
   │ All three are done: 1200 wide, with the new price, and easy to read on a
   │ phone. The green one is the calmest. The photo takes longest to load.

   ▣ See 3 pictures: red, green, with a photo   in your browser
   1 The red one
   2 The green one
   3 The one with a photo
   4 ✎ In my own words
";
    p.has(want);
    p.key(KeyCode::Char('2'));
    p.has(" ❯ 2 The green one");
    let says = p.says();
    assert!(
        says.starts_with("enter sends: The green one · → opens the session sale"),
        "{says}"
    );
    p.key(KeyCode::Enter);
    p.has("✓ Which of the three banners goes on the start page?");
    p.has("on its way");
    let (s, way) = p.way();
    let after = After {
        id: "m1".into(),
        line: WHICH.into(),
    };
    assert_eq!(way, Way::After(after));
    let r = s.reply.clone().unwrap();
    assert_eq!((r.session.as_str(), r.answers.len()), (SALE, 1));
    assert_eq!(r.answers[0].picked, ["The green one"]);
    assert_eq!(
        (r.answers[0].question.as_str(), &r.answers[0].words),
        (WHICH, &None)
    );

    p.app.answer_sent(&s, Ok(0), p.now);
    let want = "\
 ✓ Which of the three banners goes on the start page?        sent · not read yet
   The green one
";
    p.has(want);
    // The fleet's list still has it: the row stays, and nothing asks again.
    p.app.set_snapshot(f.clone());
    p.app.answers_leave(p.now + LEAVES);
    p.app.answers_leave(p.now + LEAVES * 3);
    p.has(want);
    p.hasnt("to answer");
    goes_on(&mut f, "sale");
    p.app.set_snapshot(f);
    p.has("sale has read it");
    p.app.answers_leave(p.now);
    p.app.answers_leave(p.now + LEAVES);
    assert!(!p.page().rows.iter().any(|r| r.key == key));
}

/// A choice is shown as it reads and sent as it stands there: the machine looks for it in the message.
#[test]
fn a_choice_goes_as_it_stands_in_the_text() {
    let (mut p, _, _) = asked();
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.has("   The red one");
    let (s, _) = p.way();
    let r = s.reply.unwrap();
    assert_eq!(r.answers[0].picked, ["The **red** one"]);
    let (after, answer) = match &r.way {
        Way::After(a) => (a, &r.answers[0]),
        other => panic!("{other:?}"),
    };
    assert_eq!(crate::fleet::after::fits(BANNERS, after, answer), Ok(()));
}

#[test]
fn all_it_wrote_opens_and_its_pictures_go_to_the_browser() {
    let (mut p, _, key) = asked();
    p.key(KeyCode::Enter);
    p.has("│ I drew three banners for the sale.");
    p.has("│ - the last day of the sale");
    p.hasnt("Show all");
    at_spot(&mut p, Spot::Pictures(key.clone()));
    let a = p.key(KeyCode::Enter);
    let Action::Answer(of) = a else {
        panic!("{a:?}");
    };
    let Key::Need(session, need) = key else {
        unreachable!()
    };
    assert_eq!(of, crate::fleet::view::ask_page::Of::Need { session, need });
}

/// Nothing is picked or typed before the owner does.
#[test]
fn nothing_is_filled_in() {
    let (mut p, _, key) = asked();
    assert!(!matches!(p.page().at, Spot::Choice(..)));
    assert!(p.page().words.own.get(&key).is_none_or(Input::is_empty));
    at_spot(&mut p, Spot::Choice(key, 4));
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert!(p.app.lists.held.is_empty());
}

/// The session went on: nothing was sent, the page says so, and what it asks now is read before an answer.
#[test]
fn an_answer_is_only_for_what_was_shown() {
    let (mut p, f, key) = asked();
    p.key(KeyCode::Char('4'));
    p.write("the blue one");
    p.key(KeyCode::Enter);
    let s = p.sent();
    p.app.answer_sent(&s, Err(refused(409, "moved_on")), p.now);
    p.has("Your answer was not sent: its session wrote something else meanwhile.");
    assert!(p.app.lists.held.is_empty());
    // It waits, with the same words in the fleet's list: another question for all that is known.
    p.app.set_snapshot(f);
    p.app.open_question(key.clone(), p.now);
    p.has("reading what it wrote…");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert!(p.app.lists.held.is_empty());
    p.wrote(said("m2", "And which price?\n\n- 10 €\n- 12 €", &[]));
    p.has("? And which price?");
    p.has("1 10 €");
    // What they wrote is still there, and goes nowhere by itself.
    p.has("3 ✎ the blue one");
    assert!(p.app.lists.held.is_empty());
}

/// It may be there already: nobody says that it isn't, and it is not sent again.
#[test]
fn an_answer_that_may_be_there_is_not_asked_for_again() {
    let (mut p, f, _) = asked();
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    let mut s = p.sent();
    s.tried = Some(p.now);
    p.app.answer_sent(&s, Err(refused(504, "")), p.now);
    p.has("not confirmed yet, tried again");
    p.now += AGAIN;
    let again = p.sent();
    assert_eq!(again.reply, s.reply, "under the same id");
    p.app
        .answer_sent(&again, Err(Lost::MayBeThere.into()), p.now);
    p.has("its session went on, and may have had it: look there");
    p.hasnt("yours was not used");
    p.app.set_snapshot(f);
    p.hasnt("to answer");
    p.now += AGAIN;
    assert!(p.app.answers_due(p.now, false, false).is_empty());
}

/// One that the session still waits with a minute later was not what it waits for, or not taken.
#[test]
fn a_question_that_stays_is_asked_again_after_a_while() {
    let (mut p, f, key) = asked();
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    let s = p.sent();
    p.app.answer_sent(&s, Ok(0), p.now);
    p.app.lists.just.clear();
    assert!(!p.app.waits(&key));
    p.app.lists.given.insert(key.clone(), Some(Instant::now()));
    p.app.set_snapshot(f);
    assert!(p.app.waits(&key));
}

/// The ways that an answer goes where its machine can't see to it, and what has to be as it was then.
#[test]
fn without_the_guard_the_question_stands_before_the_answer() {
    let last = Last {
        id: "m1".into(),
        owner: Some(NOW - 8 * HOUR),
    };
    let quoted = |says: &str| Way::Message {
        text: format!("You asked: “{WHICH}”\n\n{says}"),
        last: last.clone(),
    };
    let less: [fn(&mut Snapshot); 3] = [
        |f| f.server_capabilities.retain(|c| c != "reply_after"),
        |f| f.machines[0].capabilities.retain(|c| c != "reply_after"),
        // It sleeps, and the answer wakes it.
        |f| of(f, "sale").info.status = None,
    ];
    for less in less {
        let mut f = full();
        in_text(&mut f, "sale");
        less(&mut f);
        let mut p = page(f, (80, 30));
        p.wrote(banners());
        p.key(KeyCode::Char('2'));
        p.key(KeyCode::Enter);
        assert_eq!(p.way().1, quoted("The green one"));
    }
    // What the machine refuses as more than words.
    let (mut p, _, _) = asked();
    p.key(KeyCode::Char('4'));
    p.write("as in @banner.png");
    p.key(KeyCode::Enter);
    assert_eq!(p.way().1, quoted("as in @banner.png"));
}

/// The question isn't in the last message: both are there, and the answer isn't to the last one.
#[test]
fn what_it_wrote_after_the_question_is_there_too() {
    let mut f = full();
    in_text(&mut f, "sale");
    let mut p = page(f, (80, 30));
    let mut peek = said("m2", "The checks are green by now.", &[]);
    peek.asks = Some(AskingMessage {
        text: "I drew both.\n\nWhich one do you want?\n\n- red\n- green".into(),
        at: None,
    });
    p.wrote(peek);
    p.has("? Which one do you want?");
    p.has("│ I drew both.");
    p.has("│ The checks are green by now.");
    p.has("2 green");
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    let (_, way) = p.way();
    assert!(matches!(way, Way::Message { last, .. } if last.id == "m2"));
}

/// In doubt there are no choices, only their own words.
#[test]
fn what_is_no_plain_list_of_answers_takes_own_words_alone() {
    let mut f = full();
    in_text(&mut f, "sale");
    let mut p = page(f, (80, 30));
    p.wrote(said(
        "m1",
        "Shall I do these?\n\n- the cart\n- the mail",
        &[],
    ));
    p.has("? Shall I do these?");
    p.has("│ - the cart");
    p.has("   1 ✎ In my own words");
    p.hasnt("   2 ");
}

/// A session's words are its own: nothing of them is anything to the terminal.
#[test]
fn nothing_a_session_wrote_reaches_the_terminal_as_a_control() {
    let odd = "\u{1b}]0;x\u{7}\u{1b}[31m\u{9b}2J\u{202e}";
    let text = format!(
        "So{odd} far.\n\n```\ncode{odd}\n```\n\nWhich{odd} one do you want?\n\n- re{odd}d\n- green"
    );
    let mut f = full();
    in_text(&mut f, "sale");
    flagged(&mut f, "cart", &format!("Look{odd} at it"));
    at_a_plan(&mut f, "images");
    of(&mut f, "images").info.plan.as_mut().unwrap().text = format!("1. Do{odd} it");
    let mut p = page(f, (80, 40));
    let keys: Vec<Key> = p.page().rows.iter().map(|r| r.key.clone()).collect();
    assert_eq!(keys.len(), 3);
    for key in keys {
        p.now += Duration::from_secs(2);
        p.app.open_question(key, p.now);
        if let Some(key) = p.app.need_wanted(p.now) {
            let peek = said("m1", &text, &[(&format!("a{odd}"), "/w/a.png")]);
            p.app.need_read(&key, Ok(peek), p.now);
        }
        let s = p.screen();
        let bad = |c: char| c != '\n' && (c.is_control() || c == '\u{202e}');
        assert!(!s.contains(bad), "{s:?}");
    }
}

// "Needs you", and plans.

fn at_flag() -> (Page_, Snapshot, Key) {
    let mut f = full();
    flagged(&mut f, "cart", "Look at the new checkout on your phone");
    let mut p = page(f.clone(), (80, 30));
    // It takes an answer also before its session was read.
    p.has("1 Done");
    let wrote =
        "The new checkout is on the test shop. Please go through it once: I can't see what the \
                 bank's page looks like on a phone.";
    let key = p.wrote(said("m1", wrote, &[("the last step", "/w/last.png")]));
    (p, f, key)
}

#[test]
fn done_tells_the_session_and_takes_that_flag_away() {
    let (mut p, mut f, key) = at_flag();
    p.has(
        "\
 ? Look at the new checkout on your phone                             cart    2h
   │ The new checkout is on the test shop. Please go through it once: I can't
   │ see what the bank's page looks like on a phone.

   ▣ See the picture: the last step   in your browser
   1 Done
   2 ✎ In my own words
",
    );
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let (s, way) = p.way();
    let text = "You asked: “Look at the new checkout on your phone”\n\nDone".to_owned();
    let since = NOW - 2 * HOUR;
    assert_eq!(
        way,
        Way::Flag {
            text,
            since,
            done: true
        }
    );
    p.app.answer_sent(&s, Ok(0), p.now);
    p.has("✓ Look at the new checkout on your phone  Done");
    p.has("cart has it");
    p.app.set_snapshot(f.clone());
    assert!(!p.app.waits(&key));
    // A newer one is another.
    p.app.lists.just.clear();
    of(&mut f, "cart").info.needs_you.as_mut().unwrap().since = NOW - MINUTE;
    p.app.set_snapshot(f);
    p.has("1 to answer");
}

/// What they write says no more than that: the flag stays up until its session takes it down.
#[test]
fn own_words_to_a_flag_leave_it_up() {
    let (mut p, _, key) = at_flag();
    p.key(KeyCode::Char('2'));
    p.write("tomorrow, my phone is broken");
    p.key(KeyCode::Enter);
    let (s, way) = p.way();
    assert!(matches!(way, Way::Flag { done: false, .. }));
    p.app.answer_sent(&s, Ok(0), p.now);
    assert!(!p.app.waits(&key));
    assert!(p.app.lists.given[&key].is_some(), "not for good");
}

fn at_plan(cut: bool) -> Page_ {
    let mut f = full();
    at_a_plan(&mut f, "images");
    of(&mut f, "images").info.plan.as_mut().unwrap().cut = cut;
    let mut p = page(f, (80, 30));
    if cut {
        // Its machine has no more of it than that, as an older one.
        p.wrote(Peek::default());
    }
    assert_eq!(p.app.need_wanted(p.now), None, "it is all there");
    p
}

#[test]
fn a_plan_is_read_and_approved_there() {
    let mut p = at_plan(false);
    p.has(
        "\
 ? images has a plan for you to approve                             images   40m
   1. Make each product picture in three sizes
   2. Phones get the small one
 ❯ ▸ Show all of it, 12 more lines

   1 Yes, do it like this
   2 ✎ No, this should be different
",
    );
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let (s, way) = p.way();
    assert_eq!(s.reply.as_ref().unwrap().dialog, "p1");
    let Way::Plan { text } = way else {
        panic!("{way:?}");
    };
    assert!(plan::approves(&text));
    p.app.answer_sent(&s, Ok(0), p.now);
    p.has("✓ images has a plan for you to approve");
    p.has("images has read it");
}

/// Whatever stands under the no is none of a yes.
#[test]
fn words_under_the_no_never_approve_a_plan() {
    for words in ["yes", "ok, go ahead", "approve", "tests first"] {
        let mut p = at_plan(false);
        p.key(KeyCode::Char('2'));
        p.write(words);
        p.key(KeyCode::Enter);
        let (_, way) = p.way();
        let Way::Plan { text } = way else {
            panic!("{way:?}");
        };
        assert!(!plan::approves(&text), "{text}");
        assert!(text.ends_with(words));
    }
}

#[test]
fn a_plan_that_is_cut_gets_no_yes() {
    let mut p = at_plan(true);
    p.hasnt("Yes, do it like this");
    p.has("Show all that is here, 12 more lines");
    p.has("Only its start is here, so you can say yes only in the session: → opens it.");
    p.has("   1 ✎ No, this should be different");
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
}

// What can't be answered here.

#[test]
fn a_prompt_of_an_old_machine_says_what_it_is_and_why() {
    let mut f = full();
    f.machines[0]
        .capabilities
        .retain(|c| c != "prompt_answers_2");
    at_a_prompt(&mut f, "images");
    let mut p = page(f, (80, 30));
    p.has("? images wants to run a command");
    let why = "The pictures are too large for phones. This library makes them smaller.";
    p.wrote(said("m1", why, &[]));
    p.has(
        "\
 ? images wants to run a command                                    images   40m
   npm install sharp
   │ The pictures are too large for phones. This library makes them smaller.

   You can say yes only in the session: pooltime on mini-1 is too old to take
   it from here. → opens it, and this question is what you see there.
",
    );
    for c in ['1', '2'] {
        p.key(KeyCode::Char(c));
        p.key(KeyCode::Enter);
        p.ctrl('u');
    }
    assert!(p.app.lists.held.is_empty() && p.app.lists.prompts.is_empty());
}

#[test]
fn a_question_of_a_machine_that_went_offline_stays() {
    let mut f = full();
    let layout = ask(
        "Which layout for the cart?",
        false,
        &[
            ("A", "One column, the total at the bottom"),
            ("B", "Two columns, the total always in view"),
        ],
    );
    at_dialog(&mut f, "sale", "d1", &layout.question, 9 * MINUTE);
    let mut p = page(f.clone(), (80, 30));
    p.read(vec![layout]);
    of(&mut f, "sale").offline_since = Some(NOW);
    p.app.set_snapshot(f.clone());
    p.has(
        "\
 ? Which layout for the cart?                                         sale    9m
   A  One column, the total at the bottom
   B  Two columns, the total always in view

   mini-1 is offline. You can answer here once it is back.
",
    );
    p.hasnt("to answer");
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.ctrl('u');
    p.quick(KeyCode::Esc);
    p.has("? Which layout for the cart?  mini-1 is offline");
    // `→` opens what is closed, here too, and nobody gets into a session on a machine that is offline.
    p.has("→ or enter opens it");
    assert_eq!(p.key(KeyCode::Right), Action::None);
    p.has("mini-1 is offline. You can answer here once it is back.");
    p.quick(KeyCode::Esc);
    // Once it is back, it is answered as ever.
    of(&mut f, "sale").offline_since = None;
    p.app.set_snapshot(f);
    p.has("1 to answer");
    p.key(KeyCode::Enter);
    p.has("1 A");
}

/// Words that were begun stay that answer's, and never go to the assistant.
#[test]
fn what_was_begun_stays_when_the_machine_goes() {
    let (mut p, mut f, key) = asked();
    p.key(KeyCode::Char('4'));
    p.write("the blue ");
    of(&mut f, "sale").offline_since = Some(NOW);
    p.app.set_snapshot(f.clone());
    p.write("one");
    p.has("4 ✎ the blue one");
    p.has("mini-1 is offline. You can answer here once it is back.");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert!(p.app.lists.held.is_empty() && p.page().words.field.is_empty());
    of(&mut f, "sale").offline_since = None;
    p.app.set_snapshot(f);
    p.key(KeyCode::Enter);
    assert_eq!(p.sent().key, key);
}

/// Older servers and machines: what there is, and why it can't be answered. Nothing is sent, nothing fails.
#[test]
fn with_what_is_too_old_it_says_so() {
    let lacks = |f: &mut Snapshot, server: &[&str], machine: &[&str]| {
        (f.server_capabilities).retain(|c| !server.contains(&c.as_str()));
        (f.machines[0].capabilities).retain(|c| !machine.contains(&c.as_str()));
    };
    type Make = fn(&mut Snapshot);
    let all: [(&str, Make); 3] = [
        ("text", |f| in_text(f, "sale")),
        ("flag", |f| flagged(f, "sale", "Look at it")),
        ("plan", |f| at_a_plan(f, "sale")),
    ];
    for (what, make) in all {
        for (server, machine, who) in [
            (&["reply_once"][..], &[][..], "the fleet server"),
            (&[], &["reply_once"], "mini-1"),
            (&[], &["reply_once", "peek"], "mini-1"),
        ] {
            let mut f = full();
            make(&mut f);
            lacks(&mut f, server, machine);
            let mut p = page(f, (100, 30));
            if let Some(key) = p.app.need_wanted(p.now) {
                p.app.need_read(&key, Ok(banners()), p.now);
            }
            p.has(&format!("pooltime on {who} is too old"));
            p.hasnt("✎");
            p.key(KeyCode::Char('1'));
            p.key(KeyCode::Enter);
            assert!(p.app.lists.held.is_empty(), "{what}");
        }
    }
    // A machine that says nothing of pictures, nor of its last message.
    let mut f = full();
    in_text(&mut f, "sale");
    lacks(&mut f, &["reply_after"], &["reply_after"]);
    let mut p = page(f, (100, 30));
    p.wrote(Peek {
        last_text: Some("All is drawn.".into()),
        ..Peek::default()
    });
    p.has("│ All is drawn.");
    p.has("You can answer only in the session: pooltime on the fleet server is too old");
}

/// A dialog that nothing waits beside is shown with its choices.
#[test]
fn a_dialog_without_its_hook_is_shown() {
    let mut f = full();
    at_dialog(&mut f, "sale", "d1", "Which layout?", 9 * MINUTE);
    of(&mut f, "sale").info.dialog_hook = None;
    let mut p = page(f, (80, 30));
    assert_eq!(p.app.dialog_wanted(p.now), None);
    let q = ask("Which layout?", false, &[("A", "One"), ("B", "Two")]);
    p.wrote(Peek {
        question: Some(OpenQuestion {
            tool_use_id: "d1".into(),
            questions: vec![q],
            at: None,
        }),
        ..Peek::default()
    });
    p.has("   A  One\n   B  Two\n");
    p.has("You can answer only in the session: nothing takes it from here right now.");
}

/// An answer that wasn't used: the flag is still up, and is there again, with what they wrote.
#[test]
fn a_flag_whose_answer_was_not_used_is_asked_again() {
    for words in [None, Some("my phone is broken")] {
        let (mut p, f, key) = at_flag();
        match words {
            None => p.key(KeyCode::Char('1')),
            Some(w) => {
                p.key(KeyCode::Char('2'));
                p.write(w);
                Action::None
            }
        };
        p.key(KeyCode::Enter);
        let s = p.sent();
        p.app.answer_sent(&s, Err(refused(409, "moved_on")), p.now);
        p.has("Your answer was not sent: its session was at something else just then.");
        p.app.set_snapshot(f);
        assert!(p.app.waits(&key));
        p.app.open_question(key, p.now);
        p.has("1 Done");
        if let Some(w) = words {
            p.has(&format!("2 ✎ {w}"));
        }
    }
}

/// A refusal is of that moment: an hour later the same flag can be answered.
#[test]
fn a_refused_answer_closes_nothing_for_good() {
    let (mut p, f, key) = at_flag();
    p.key(KeyCode::Char('2'));
    p.write("later");
    p.key(KeyCode::Enter);
    let s = p.sent();
    p.app.answer_sent(
        &s,
        Err(Lost::Refused("it is at a prompt".into()).into()),
        p.now,
    );
    p.has("Your answer was not taken: it is at a prompt. What you wrote is still there.");
    p.app.set_snapshot(f);
    p.app.open_question(key, p.now);
    p.has("1 Done");
    p.has("2 ✎ later");
}

/// A script that is polled over and over ends now and then: the question isn't over for that.
#[test]
fn a_script_that_ends_leaves_the_question_being_answered_open() {
    let (mut p, mut f, key) = at_flag();
    p.key(KeyCode::Char('2'));
    p.write("my phone is broken");
    of(&mut f, "cart").info.needs_you.as_mut().unwrap().ended = true;
    p.app.set_snapshot(f);
    assert_eq!(p.page().open_question(), Some(&key));
    p.key(KeyCode::Enter);
    let (_, way) = p.way();
    assert!(matches!(way, Way::Flag { .. }), "{way:?}");
}

/// What they typed is theirs, also when what it was for is gone.
#[test]
fn own_words_to_what_is_gone_are_in_the_field() {
    let (mut p, mut f, _) = at_flag();
    p.key(KeyCode::Char('2'));
    p.write("my phone is broken");
    p.key(KeyCode::Enter);
    let s = p.sent();
    of(&mut f, "cart").info.needs_you = None;
    p.app.set_snapshot(f);
    p.app.answer_sent(&s, Err(Lost::WentOn.into()), p.now);
    p.has("Your answer was not used: its session went on meanwhile.");
    let failed = p.page().words.failed.clone().unwrap();
    assert!(
        failed.ends_with("What you wrote is in the field."),
        "{failed}"
    );
    assert_eq!(p.page().words.field.text, "my phone is broken");
}

/// It writes back to what they said, with its flag still up.
#[test]
fn what_it_asks_after_their_words_is_there_beside_its_flag() {
    let (mut p, mut f, key) = at_flag();
    p.key(KeyCode::Char('2'));
    p.write("my phone is broken");
    p.key(KeyCode::Enter);
    let s = p.sent();
    p.app.answer_sent(&s, Ok(0), p.now);
    p.app.lists.just.clear();
    in_text(&mut f, "cart");
    p.app.set_snapshot(f);
    assert!(!p.app.waits(&key));
    p.has("1 to answer");
    p.has("? answer the question about the pictures");
}

/// The few words that the fleet's list has of a question change, and it is the same one: nothing is lost.
#[test]
fn a_question_that_is_listed_in_other_words_goes_on() {
    let (mut p, mut f, _) = asked();
    p.key(KeyCode::Char('4'));
    p.write("the blue ");
    of(&mut f, "sale").info.needs = Some("pick a banner".into());
    p.app.set_snapshot(f.clone());
    p.write("one");
    p.has("4 ✎ the blue one");
    p.hasnt("That question is over");
    let key = p.wrote(banners());
    assert!(matches!(&key, Key::Need(_, n) if *n == Need::of(&of(&mut f, "sale").info).unwrap()));
    p.has("? Which of the three banners goes on the start page?");
    p.key(KeyCode::Enter);
    assert_eq!(p.sent().key, key);
    // Another question under other words: it is read before anything is answered, and nothing goes by itself.
    let (mut p, mut f, _) = asked();
    p.key(KeyCode::Char('4'));
    p.write("the blue one");
    of(&mut f, "sale").info.needs = Some("pick a price".into());
    p.app.set_snapshot(f);
    p.wrote(said("m2", "And which price?\n\n- 10 €\n- 12 €", &[]));
    p.has("? And which price?");
    p.has("3 ✎ the blue one");
    assert!(p.app.lists.held.is_empty());
}

/// Another question in the same few words: what was read once doesn't stay.
#[test]
fn what_it_wrote_is_read_again_when_it_opens_again() {
    let (mut p, _, key) = asked();
    assert_eq!(p.app.need_wanted(p.now), None);
    p.quick(KeyCode::Esc);
    p.app.open_question(key.clone(), p.now);
    p.has("1 The red one");
    p.wrote(said("m2", "And which price?\n\n- 10 €\n- 12 €", &[]));
    p.has("? And which price?");
    p.hasnt("The red one");
    assert_eq!(p.app.need_wanted(p.now), None, "once is enough");
}

const SHOPS: &str = "Which one goes live?\n\n- the old shop\n- the new shop";

/// The question under the cursor changes while they type: it stays in their words, and no number comes to mean
/// another choice.
#[test]
fn a_question_that_changes_takes_no_answer_that_was_for_the_one_before() {
    // By other words in the fleet's list, and by opening it again.
    for again in [false, true] {
        for (before, own) in [("Shall I build it?", '1'), (BANNERS, '4')] {
            let mut f = full();
            in_text(&mut f, "sale");
            let mut p = page(f.clone(), (80, 30));
            let key = p.wrote(said("m1", before, &[]));
            if again {
                p.quick(KeyCode::Esc);
                p.app.open_question(key, p.now);
                p.now += AGAIN;
            } else {
                of(&mut f, "sale").info.needs = Some("pick a shop".into());
                p.app.set_snapshot(f);
            }
            p.key(KeyCode::Char(own));
            p.write("no, ");
            p.wrote(said("m2", SHOPS, &[]));
            p.write("wait");
            p.has("3 ✎ no, wait");
            assert!(
                p.page().words.field.is_empty(),
                "nothing of it is for the assistant"
            );
            p.now += AGAIN;
            p.key(KeyCode::Enter);
            let (_, way) = p.way();
            let Way::After(after) = way else {
                panic!("{way:?}")
            };
            assert_eq!(after.id, "m2");
            let held = p.app.lists.held[0].reply.clone().unwrap();
            assert_eq!(held.answers[0].words.as_deref(), Some("no, wait"));
        }
        // A number that was pressed for a choice of the one before.
        let (mut p, mut f, key) = asked();
        if again {
            p.quick(KeyCode::Esc);
            p.app.open_question(key, p.now);
            p.now += AGAIN;
        } else {
            of(&mut f, "sale").info.needs = Some("pick a shop".into());
            p.app.set_snapshot(f);
        }
        p.key(KeyCode::Char('2'));
        p.wrote(said("m2", SHOPS, &[]));
        p.now += AGAIN;
        p.key(KeyCode::Enter);
        assert!(p.app.lists.held.is_empty());
    }
}

/// What it wrote now can only be answered there: the rest of their sentence stays theirs, and goes nowhere.
#[test]
fn words_go_on_in_a_question_that_takes_none_any_more() {
    let (mut p, _, key) = asked();
    p.quick(KeyCode::Esc);
    p.app.open_question(key, p.now);
    p.now += AGAIN;
    p.key(KeyCode::Char('4'));
    p.write("no, ");
    p.wrote(Peek {
        last_text: Some("A very long report".into()),
        ..Peek::default()
    });
    p.write("wait");
    p.has("✎ no, wait");
    p.has("You can answer only in the session: it wrote more than can be shown here.");
    p.now += AGAIN;
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert!(p.app.lists.held.is_empty() && p.page().words.field.is_empty());
}

/// Answered in the browser with no page open, and listed in other words since: refused, it waits again.
#[test]
fn an_answer_from_the_browser_keeps_its_question_when_that_is_renamed() {
    for refused in [true, false] {
        let (mut p, mut f, key) = asked();
        let a = FromWeb {
            id: "w1".into(),
            list: None,
            key: key.clone(),
            picked: None,
            words: None,
            reply: None,
            questions: Vec::new(),
        };
        let page = p.app.lists.page.take();
        p.app.web_goes(a.clone());
        p.app.lists.page = page;
        of(&mut f, "sale").info.needs = Some("pick a banner".into());
        p.app.set_snapshot(f.clone());
        p.hasnt("to answer");
        let now = p.now;
        match refused {
            true => p.app.web_back(&a),
            false => p.app.web_arrived("sale", Some(a), 0, now),
        }
        p.app.lists.just.clear();
        match refused {
            true => {
                p.app.set_snapshot(f);
                p.has("1 to answer");
            }
            false => assert!(
                p.app.lists.given.values().all(Option::is_some),
                "not for good"
            ),
        }
    }
}

/// While their answer is on its way, or just there, the fleet's list says the question in other words.
#[test]
fn an_answered_question_in_other_words_is_not_asked_twice() {
    for arrived in [false, true] {
        let (mut p, mut f, _) = asked();
        p.key(KeyCode::Char('2'));
        p.key(KeyCode::Enter);
        let s = p.sent();
        if arrived {
            p.app.answer_sent(&s, Ok(0), p.now);
            p.app.lists.just.clear();
        }
        of(&mut f, "sale").info.needs = Some("pick a banner".into());
        p.app.set_snapshot(f.clone());
        p.hasnt("to answer");
        p.hasnt("has read it");
        if !arrived {
            p.app.answer_sent(&s, Ok(0), p.now);
            p.has("sent · not read yet");
        }
        assert_eq!(
            p.page()
                .rows
                .iter()
                .filter(|r| matches!(r.key, Key::Need(..)))
                .count(),
            1
        );
    }
}

/// Words that may have arrived are in the row, and not one `enter` away from going once more.
#[test]
fn own_words_that_may_be_there_are_not_put_in_the_field() {
    let (mut p, f, _) = at_flag();
    p.key(KeyCode::Char('2'));
    p.write("my phone is broken");
    p.key(KeyCode::Enter);
    let mut s = p.sent();
    s.tried = Some(p.now);
    p.app.answer_sent(&s, Err(Lost::MayBeThere.into()), p.now);
    p.has("You wrote: my phone is");
    p.hasnt("was not used");
    assert!(p.page().words.field.is_empty());
    // Should its flag still be up in a minute, it is there again.
    let until = p.app.lists.given.values().next().copied().flatten();
    assert!(until.is_some_and(|t| t <= p.now + Duration::from_secs(60)));
    p.app.set_snapshot(f);
}

/// What stood beside the flag when they answered it is no new question.
#[test]
fn the_text_beside_an_answered_flag_waits_for_nothing() {
    let (mut p, mut f, _) = at_flag();
    in_text(&mut f, "cart");
    p.app.set_snapshot(f.clone());
    p.key(KeyCode::Char('2'));
    p.write("later");
    p.key(KeyCode::Enter);
    let s = p.sent();
    p.app.answer_sent(&s, Ok(0), p.now);
    p.app.lists.just.clear();
    p.app.set_snapshot(f);
    p.hasnt("to answer");
}

/// Its rest can't be read now: its start is there, and a no; the yes comes with the rest.
#[test]
fn a_long_plan_that_cannot_be_read_shows_its_start() {
    let mut f = full();
    at_a_plan(&mut f, "images");
    of(&mut f, "images").info.plan.as_mut().unwrap().cut = true;
    let mut p = page(f, (80, 30));
    let key = p.app.need_wanted(p.now).expect("it is read");
    p.app.need_read(&key, Err("no answer".into()), p.now);
    p.has("1. Make each product picture in three sizes");
    p.has("1 ✎ No, this should be different");
    p.key(KeyCode::Char('1'));
    p.write("smaller");
    p.now += AGAIN;
    p.wrote(Peek {
        plan: Some(pooltime_plugin::WholePlan {
            id: "p1".into(),
            text: PLAN.into(),
            cut: false,
        }),
        ..Peek::default()
    });
    p.has("1 Yes, do it like this");
    p.has("2 ✎ smaller");
    p.now += AGAIN;
    p.key(KeyCode::Enter);
    let (_, way) = p.way();
    assert_eq!(
        way,
        Way::Plan {
            text: "No, keep planning: smaller".into()
        }
    );
}

/// A flag in words that can't be quoted as they are is still named in the answer to it.
#[test]
fn an_answer_to_a_flag_always_says_which() {
    let mut f = full();
    flagged(&mut f, "cart", "Approve “the release” for @everybody\nnow");
    let mut p = page(f, (80, 30));
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let (_, way) = p.way();
    let Way::Flag { text, .. } = way else {
        panic!("{way:?}")
    };
    assert_eq!(
        text,
        "You asked: “Approve the release for everybody now”\n\nDone"
    );
}

/// Somebody else wrote to the session since: that is not what they answer to.
#[test]
fn a_word_of_the_assistant_since_is_another_last_one() {
    let peek = said("m1", "Which?", &[]);
    let later = Peek {
        asked_at: Some(NOW),
        ..peek.clone()
    };
    assert_ne!(
        super::super::Last::of(&peek),
        super::super::Last::of(&later)
    );
}

/// A session can be missing from the list for a moment.
#[test]
fn a_session_that_comes_back_is_read() {
    let mut f = full();
    in_text(&mut f, "sale");
    let mut p = page(f.clone(), (80, 30));
    let key = p.app.need_wanted(p.now).expect("it is read");
    let mut none = f.clone();
    none.sessions.retain(|s| s.info.session_id != SALE);
    p.app.set_snapshot(none);
    p.app.need_read(&key, Ok(banners()), p.now);
    p.app.set_snapshot(f);
    p.now += AGAIN;
    p.app.open_question(key, p.now);
    p.wrote(banners());
    p.has("1 The red one");
}

#[test]
fn a_session_that_moves_says_so() {
    let mut f = full();
    in_text(&mut f, "sale");
    of(&mut f, "sale").info.moving = Some(Moving {
        move_id: "m1".into(),
        to: "mini-2".into(),
        from: "mini-1".into(),
        step: MoveStep::Packing,
        detail: None,
        error: None,
        started_at: "2027-01-01T00:00:00Z".into(),
    });
    let mut p = page(f, (100, 30));
    p.has("Its session is moving to another machine. You can answer here once it is there.");
    p.hasnt("reading what it wrote");
}

/// The fleet's list has the start of a long plan: the rest is read, and only then is there a yes.
#[test]
fn a_long_plan_is_read_whole_before_its_yes() {
    let mut f = full();
    at_a_plan(&mut f, "images");
    let plan = of(&mut f, "images").info.plan.as_mut().unwrap();
    (plan.text, plan.cut) = ("1. Make each product picture in three sizes".into(), true);
    let mut p = page(f, (80, 30));
    p.has("reading what it wrote…");
    p.hasnt("✎");
    p.wrote(Peek {
        plan: Some(pooltime_plugin::WholePlan {
            id: "p1".into(),
            text: PLAN.into(),
            cut: false,
        }),
        ..Peek::default()
    });
    p.has("Show all of it, 12 more lines");
    p.has("1 Yes, do it like this");
    p.hasnt("Only its start is here");
}

/// `DRAWN=<folder> cargo test --lib page::tests::whole -- --ignored` writes the screens.
#[test]
#[ignore = "writes pictures"]
fn write_them() {
    let Ok(folder) = std::env::var("DRAWN") else {
        return;
    };
    std::fs::create_dir_all(&folder).unwrap();
    let keep = |name: &str, p: &mut Page_| {
        let file = std::path::Path::new(&folder).join(name);
        std::fs::write(file.with_extension("txt"), p.screen()).unwrap();
        std::fs::write(file.with_extension("html"), html(p)).unwrap();
    };
    let (mut p, _, _) = asked();
    p.key(KeyCode::Char('2'));
    keep("text", &mut p);
    p.key(KeyCode::Enter);
    let s = p.sent();
    p.app.answer_sent(&s, Ok(0), p.now);
    keep("text-sent", &mut p);
    let (mut p, _, _) = at_flag();
    p.key(KeyCode::Char('1'));
    keep("flag", &mut p);
    let mut p = at_plan(false);
    p.key(KeyCode::Char('1'));
    keep("plan", &mut p);
}
