//! What other sessions wait for, answered on the page: into the right dialog or prompt, once, and
//! only what was read.

use super::*;
use crate::fleet::proto::{Command, PermissionPrompt, PromptField, PromptGap};
use crate::fleet::view::allow::Outcome;
use crate::fleet::view::ask_page::Of;
use pooltime_plugin::{Belongs, OpenQuestion, Peek, Question, QuestionOption, Shown as File};

/// Session `name` of `f`.
pub fn of<'a>(f: &'a mut Snapshot, name: &str) -> &'a mut FleetSession {
    let id = format!("s-{name}");
    f.sessions
        .iter_mut()
        .find(|s| s.info.session_id == id)
        .unwrap()
}

/// The fleet with all that answering takes, and only what `keep` waits for.
pub fn able() -> Snapshot {
    let mut f = fleet();
    f.server_capabilities = ["lists", "reply_as_shown", "prompt_answers_2"]
        .map(str::to_owned)
        .to_vec();
    f.machines[0].capabilities = ["shown_answers", "prompt_answers_2"]
        .map(str::to_owned)
        .to_vec();
    let images = &mut of(&mut f, "images").info;
    (images.status, images.waiting_for) = (Some(SessionStatus::Busy), None);
    images.state = SessionState::Working;
    f
}

/// Session `name` waits at dialog `id`, which asks `text` first.
pub fn at_dialog(f: &mut Snapshot, name: &str, id: &str, text: &str, ago: u64) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    i.waiting_for = Some("input needed".into());
    i.started_at = Some(NOW - ago);
    (i.dialog, i.dialog_hook) = (Some(id.into()), Some(id.into()));
    i.asked = Some(crate::fleet::proto::Asked {
        text: text.into(),
        more: 0,
    });
}

/// It goes on: nothing is open there any more.
pub fn goes_on(f: &mut Snapshot, name: &str) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Working, Some(SessionStatus::Busy));
    (i.waiting_for, i.dialog, i.dialog_hook, i.asked) = (None, None, None, None);
    i.prompt_hooks.clear();
}

pub fn at_prompts(f: &mut Snapshot, name: &str, ids: &[&str]) {
    let i = &mut of(f, name).info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    i.waiting_for = Some("permission prompt".into());
    i.started_at = Some(NOW - 40 * MINUTE);
    (i.cwd, i.project_dir) = ("/w/shop".into(), "/w/shop".into());
    i.prompt_hooks = ids.iter().map(|s| (*s).to_owned()).collect();
}

pub fn ask(text: &str, several: bool, options: &[(&str, &str)]) -> Question {
    Question {
        question: text.into(),
        header: None,
        multi_select: several,
        options: (options.iter())
            .map(|(l, d)| QuestionOption {
                label: (*l).into(),
                description: Some((*d).to_owned()).filter(|d| !d.is_empty()),
                preview: None,
            })
            .collect(),
    }
}

pub fn note() -> Question {
    let all = [
        ("Order mails no longer go out twice", ""),
        ("The right total with 2 coupons", ""),
        ("Smaller pictures", ""),
    ];
    ask("Which of these go into the release note?", true, &all)
}

pub fn colour() -> Question {
    ask(
        "Which colour for the sale banner?",
        false,
        &[("Red", "As last year."), ("Green", "")],
    )
}

pub fn prompt(id: &str, tool: &str, fields: &[(&str, &str)]) -> PermissionPrompt {
    PermissionPrompt {
        id: id.into(),
        digest: format!("digest-{id}"),
        tool: tool.into(),
        input: (fields.iter())
            .map(|(n, t)| PromptField {
                name: (*n).into(),
                text: (*t).into(),
                length: t.chars().count(),
                lines: t.split('\n').count(),
                ..PromptField::default()
            })
            .collect(),
        cwd: "/w/shop".into(),
        allowable: true,
        ..PermissionPrompt::default()
    }
}

pub fn install(id: &str) -> PermissionPrompt {
    let says = "Install the library that makes the pictures smaller";
    prompt(
        id,
        "Bash",
        &[("command", "npm install sharp"), ("description", says)],
    )
}

/// What a session's machine answers when it is asked for its dialog.
pub fn peek(q: OpenQuestion, belongs: Vec<Belongs>) -> Peek {
    Peek {
        question: Some(q),
        belongs,
        ..Peek::default()
    }
}

/// The page without questions of the list's own, with `f`.
pub fn page_of(f: Snapshot, size: (u16, u16)) -> Page_ {
    let mut l = day();
    l["questions"] = json!({});
    let mut p = Page_::open(&l, size);
    p.app.lists.page = None;
    p.app.set_snapshot(f);
    let own = p.app.snap.sessions[0].clone();
    assert!(p.app.open_page(&own));
    p.screen();
    p.come(&l);
    p
}

impl Page_ {
    /// The open dialog is asked for, and this is what it asks.
    pub fn read(&mut self, questions: Vec<Question>) {
        self.read_with(questions, Vec::new());
    }

    /// [`Self::read`], with what belongs to each question.
    pub fn read_with(&mut self, questions: Vec<Question>, belongs: Vec<Belongs>) {
        let (session, id) = self.app.dialog_wanted(self.now).expect("it is asked for");
        assert_eq!(self.app.dialog_wanted(self.now), None, "once");
        let q = OpenQuestion {
            tool_use_id: id.clone(),
            questions,
            at: None,
        };
        self.app
            .dialog_read(&session, &id, Ok(peek(q, belongs)), self.now);
        self.screen();
    }

    /// The same for the open prompt, which stands there for a while then.
    pub fn read_prompt(&mut self, p: PermissionPrompt) {
        let (_, id) = self.app.ask_wanted(self.now).expect("it is asked for");
        assert_eq!(id, p.id);
        self.app.ask_read(&id, Ok(vec![p]), self.now);
        // The page takes the clock for when it came up.
        self.now = self.now.max(Instant::now());
        self.screen();
        self.now += Duration::from_secs(2);
        self.screen();
    }

    fn held(&mut self) -> Vec<Send> {
        let t = self.now;
        self.app.answers_due(t, false, false)
    }
}

fn refused(status: u16, code: Option<&str>) -> anyhow::Error {
    retry::Refused {
        status: reqwest::StatusCode::from_u16(status).unwrap(),
        retry_after: None,
        message: "the session doesn't ask just what you were shown".into(),
        code: code.map(str::to_owned),
    }
    .into()
}

fn picked(s: &Send) -> Vec<Vec<String>> {
    let r = s.reply.as_ref().unwrap();
    r.answers.iter().map(|a| a.picked.clone()).collect()
}

#[test]
fn a_flag_whose_script_ended_is_not_asked_for() {
    let mut sent = able();
    sent.sessions[0].info.needs_you = Some(crate::fleet::proto::NeedsYou {
        what: "Plug in your iPhone".into(),
        since: 5,
        ended: true,
        ..Default::default()
    });
    // As a view has it: read from the server's answer.
    let read: Snapshot = serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();
    let need = crate::fleet::view::page::need::Need::of(&read.sessions[0].info);
    assert!(
        !matches!(need, Some(crate::fleet::view::page::need::Need::Flag(_))),
        "{need:?}"
    );
    // A script may be started again in a moment: what is open for it, or on its way to it, stands.
    let flag = crate::fleet::view::page::need::Need::Flag(5);
    assert!(flag.stands(&read.sessions[0].info));
}

#[test]
fn a_dialog_is_read_when_it_opens_and_answered_with_what_was_shown() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        5 * MINUTE,
    );
    let mut p = page_of(f.clone(), (104, 52));
    p.has("? Which colour for the sale banner?");
    p.has("reading what it asks…");
    p.key(KeyCode::Enter);
    p.read(vec![colour()]);
    p.has("   1 Red\n       As last year.\n   2 Green\n   3 ✎ In my own words");
    // It came up only now.
    p.quick(KeyCode::Char('2'));
    p.quick(KeyCode::Enter);
    p.has("not sent: enter again");
    p.key(KeyCode::Char('2'));
    assert!(p.says().starts_with("enter to answer: Green"));
    p.quick(KeyCode::Enter);
    p.has("✓ Which colour for the sale banner?  Green");
    p.has("on its way");
    let sent = p.held();
    assert_eq!(sent.len(), 1);
    let r = sent[0].reply.clone().unwrap();
    assert_eq!((r.session.as_str(), r.dialog.as_str()), ("s-sale", "d1"));
    assert_eq!(picked(&sent[0]), [["Green"]]);
    assert_eq!(
        r.shown[0].options[0].description.as_deref(),
        Some("As last year.")
    );
    assert!(p.held().is_empty(), "once");
    p.app.answer_sent(&sent[0], Ok(0), p.now);
    p.has("✓ Which colour for the sale banner?  Green");
    // The fleet's list still has it, and a page opened again doesn't ask it again.
    p.app.set_snapshot(f.clone());
    p.hasnt("to answer");
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    let mut p2 = p;
    p2.app.lists.page = None;
    let own = p2.app.snap.sessions[0].clone();
    p2.app.open_page(&own);
    let mut l = day();
    l["questions"] = json!({});
    p2.come(&l);
    p2.hasnt("Which colour");
    // Over there: nothing of it stays, also while its session still says that it waits.
    let i = &mut of(&mut f, "sale").info;
    (i.dialog, i.dialog_hook) = (None, None);
    p2.app.set_snapshot(f);
    p2.hasnt("Which colour");
    assert!(p2.app.lists.given.is_empty());
}

#[test]
fn a_question_that_takes_several_is_ticked_by_numbers() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which of these go into the release note?",
        8 * MINUTE,
    );
    let mut p = page_of(f, (104, 52));
    p.read(vec![note()]);
    p.has("   1 ☐ Order mails no longer go out twice");
    assert!(p.says().starts_with("1–3 to tick, then enter"));
    p.key(KeyCode::Char('1'));
    p.quick(KeyCode::Char('2'));
    p.has("   1 ☑ Order mails no longer go out twice");
    p.has(" ❯ 2 ☑ The right total with 2 coupons");
    assert!(p.says().starts_with("enter to answer: 1 and 2"));
    // Typing on makes it text, and the ticks go back.
    p.quick(KeyCode::Char('x'));
    assert_eq!(p.page().words.field.text, "12x");
    p.hasnt("☑");
    p.ctrl('u');
    // Without a tick `enter` ticks, and only then sends.
    p.key(KeyCode::Down);
    assert!(p.says().starts_with("enter to tick it"));
    p.key(KeyCode::Enter);
    p.has(" ❯ 1 ☑ Order");
    p.quick(KeyCode::Down);
    p.quick(KeyCode::Down);
    p.quick(KeyCode::Char(' '));
    p.quick(KeyCode::Down);
    p.write("and the new login");
    assert!(p.says().starts_with("enter to answer: 1, 3 and your words"));
    p.key(KeyCode::Enter);
    let sent = p.held();
    assert_eq!(
        picked(&sent[0]),
        [["Order mails no longer go out twice", "Smaller pictures"]]
    );
    let r = sent[0].reply.as_ref().unwrap();
    assert_eq!(r.answers[0].words.as_deref(), Some("and the new login"));
    assert!(r.shown[0].multi_select);
}

/// A click takes a tick away again, and never sends.
#[test]
fn a_click_only_ticks() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which of these?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![note()]);
    p.now += Duration::from_secs(5);
    let key = p.page().open_question().unwrap().clone();
    let down = MouseEventKind::Down(MouseButton::Left);
    let spot = Some(Spot::Choice(key, 2));
    p.app.page_mouse(down, spot.clone(), p.now);
    p.has("2 ☑");
    p.app.page_mouse(down, spot, p.now);
    p.has("2 ☐");
    assert!(p.app.lists.held.is_empty());
}

#[test]
fn a_dialog_with_several_questions_goes_step_by_step_with_one_reply() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f, (104, 52));
    p.read(vec![
        colour(),
        note(),
        ask("How long?", false, &[("A week", ""), ("A month", "")]),
    ]);
    p.has("? Which colour for the sale banner?   question 1 of 3");
    p.key(KeyCode::Char('1'));
    let says = "enter to answer: Red · sent after the last question";
    assert!(p.says().starts_with(says));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.has("✓ Which colour for the sale banner?  Red");
    p.has("? Which of these go into the release note?   question 2 of 3");
    // An `enter` that was meant for the one before.
    p.quick(KeyCode::Char('3'));
    p.quick(KeyCode::Enter);
    p.has("not sent: enter again");
    p.key(KeyCode::Enter);
    p.has("? How long?   question 3 of 3");
    p.key(KeyCode::Char('3'));
    p.write("until june");
    // Back to the first: what was begun is kept, and the later answers too.
    p.app.lists.page.as_mut().unwrap().at =
        Spot::Step(Key::Dialog("s-sale".into(), "d1".into()), 0);
    assert!(p.says().starts_with("enter to change this answer"));
    p.key(KeyCode::Enter);
    p.has("? Which colour for the sale banner?   question 1 of 3");
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    p.has("3 ✎ until june");
    p.key(KeyCode::Char('3'));
    p.key(KeyCode::Enter);
    p.has("Green; Smaller pictures; until june");
    // Changed in time it opens at its last question, with all the answers.
    assert_eq!(p.app.lists.held.len(), 1);
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.has("3 ✎ until june");
    p.key(KeyCode::Char('1'));
    assert!(!p.says().contains("last question"));
    p.key(KeyCode::Enter);
    let sent = p.held();
    assert_eq!(
        picked(&sent[0]),
        [["Green"], ["Smaller pictures"], ["A week"]]
    );
    assert_eq!(sent[0].reply.as_ref().unwrap().answers[2].words, None);
}

/// The session went on and asks something else: no pick made for the first reaches the second.
#[test]
fn another_dialog_of_the_same_session_is_another_question() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('3'));
    p.write("blue");
    at_dialog(&mut f, "sale", "d2", "Delete the old banners?", MINUTE);
    p.app.set_snapshot(f.clone());
    p.has("– Which colour for the sale banner?  no longer waits for you");
    p.has("? Delete the old banners?");
    assert_eq!(p.page().open, None, "it doesn't open by itself");
    assert_eq!(p.page().words.field.text, "blue", "nothing typed is lost");
    // An `enter` meant for the first doesn't send it as something else (the page takes the clock).
    let since = p.now + Duration::from_secs(1);
    p.app.lists.page.as_mut().unwrap().moved = Some(since);
    assert_eq!(p.quick(KeyCode::Enter), Action::None);
    p.has("not sent: enter again");
    assert!(p.app.lists.held.is_empty());
    // An answer that is held when the dialog changes still names the first.
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    at_dialog(&mut f, "sale", "d2", "Delete the old banners?", MINUTE);
    p.app.set_snapshot(f);
    let sent = p.held();
    assert_eq!(sent[0].reply.as_ref().unwrap().dialog, "d1");
    p.app
        .answer_sent(&sent[0], Err(refused(409, Some("moved_on"))), p.now);
    p.has("– Which colour for the sale banner?");
    p.has("it is not open there any more: yours was not used");
    p.has("? Delete the old banners?");
}

/// The same answer goes under the same id until it is known to be there; one that may have arrived
/// can't be changed.
#[test]
fn a_dialogs_answer_is_tried_again_as_the_same_one() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let first = p.held().remove(0);
    // Its machine went away: it never got there, and says who it waits for.
    of(&mut f, "sale").offline_since = Some(NOW);
    p.app.set_snapshot(f.clone());
    p.app
        .answer_sent(&first, Err(refused(409, Some("try_again"))), p.now);
    p.has("waits for mini-1");
    assert!(p
        .says()
        .starts_with("enter changes your answer, until its session has read it"));
    p.now += AGAIN;
    let again = p.held().remove(0);
    assert_eq!(again.reply, first.reply);
    let mut lost = again.clone();
    lost.tried = Some(p.now);
    p.app.answer_sent(&lost, Err(refused(504, None)), p.now);
    p.has("not confirmed yet, tried again");
    p.key(KeyCode::Enter);
    assert_eq!(p.app.lists.held.len(), 1, "it may be there");
    p.now += AGAIN;
    let third = p.held().remove(0);
    assert_eq!(
        (third.reply, third.tried),
        (first.reply.clone(), lost.tried)
    );
    p.app
        .answer_sent(&lost, Err(refused(409, Some("answered_first"))), p.now);
    p.has("answered in its session first: yours was not used");
    // Nothing that comes late changes that.
    p.app.answer_sent(&first, Ok(0), p.now);
    p.has("answered in its session first");
}

#[test]
fn a_dialog_that_refuses_the_answer_is_left_to_its_session() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f, (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('3'));
    p.write("blue");
    p.key(KeyCode::Enter);
    let sent = p.held().remove(0);
    p.app
        .answer_sent(&sent, Err(refused(409, Some("not_as_shown"))), p.now);
    p.has("Your answer was not taken: the session doesn't ask just what you were shown.");
    assert_eq!(p.page().words.field.text, "blue");
    p.ctrl('u');
    p.key(KeyCode::Enter);
    p.has("You can answer only in the session: nothing takes it from here right now.");
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
}

/// Nothing is answered that isn't all there to read, or that nothing takes from here.
#[test]
fn what_can_not_be_answered_here_says_so() {
    let mut preview = colour();
    preview.options[0].preview = Some("a picture".into());
    let mut twice = colour();
    twice.options[1].label = "Red".into();
    for q in [preview, twice] {
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
        let mut p = page_of(f, (104, 52));
        p.read(vec![q]);
        p.has("You can answer only in the session: it has more to it than can be shown here.");
        p.key(KeyCode::Char('1'));
        p.key(KeyCode::Enter);
        assert!(p.app.lists.held.is_empty());
    }
    let old: [fn(&mut Snapshot); 4] = [
        |f| f.server_capabilities.retain(|c| c != "reply_as_shown"),
        |f| f.machines[0].capabilities.clear(),
        |f| of(f, "sale").info.dialog_hook = None,
        |f| of(f, "sale").info.dialog_hook = Some("d9".into()),
    ];
    for (i, less) in old.iter().enumerate() {
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
        less(&mut f);
        let mut p = page_of(f, (104, 52));
        // A hook beside another dialog is that one's.
        if i < 3 {
            p.has(
                [
                    "pooltime on the fleet server is too old",
                    "pooltime on mini-1 is too old",
                ][i.min(1)],
            );
            p.hasnt("In my own words");
            assert_eq!(p.app.dialog_wanted(p.now), None);
        }
    }
    // What is hidden says so, and can be answered.
    let mut q = colour();
    q.options[0].description = Some("With key •••".into());
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![q]);
    p.has("Something in it looks like a password or key and is hidden: •••");
}

#[test]
fn a_long_dialog_shows_its_start_and_what_it_asks() {
    let mut q = colour();
    q.question = format!("{}Which colour?", "A line about it.\n".repeat(60));
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (104, 30));
    p.read(vec![q]);
    p.has(" ? Which colour?");
    p.has("❯ ▸ Show all of it, 5");
    p.has("1 Red");
    p.key(KeyCode::Enter);
    assert!(p.page().all.len() == 1);
    // One long sentence isn't cut without a word either.
    let mut q = colour();
    q.question = "so long ".repeat(400);
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (80, 24));
    p.read(vec![q]);
    p.has("▸ Show all of it, ");
    p.has("3 ✎ In my own words");
}

/// What was picked and written outlives the page, and a dialog that couldn't be read is asked again.
#[test]
fn a_begun_dialog_is_still_there_after_the_page_was_left() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "d1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f, (104, 52));
    let (s, id) = p.app.dialog_wanted(p.now).unwrap();
    p.app.dialog_read(&s, &id, Err("no answer".into()), p.now);
    p.has("What it asks could not be read: no answer.");
    assert_eq!(p.app.dialog_wanted(p.now), None, "not at once");
    p.now += AGAIN;
    p.read(vec![colour(), note()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('2'));
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
    assert!(!p.app.page_settled(), "a restart would lose it");
    let own = p.app.snap.sessions[0].clone();
    p.app.open_page(&own);
    let mut l = day();
    l["questions"] = json!({});
    p.come(&l);
    p.has("✓ Which colour for the sale banner?  Red");
    p.has("2 ☑ The right total");
}

// Permission prompts.

fn waiting_prompt(size: (u16, u16)) -> (Page_, Snapshot) {
    let mut f = able();
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = page_of(f.clone(), size);
    p.has("? images wants your permission");
    p.has("reading what it asks…");
    p.read_prompt(install("p1"));
    (p, f)
}

fn answer(a: Action) -> crate::fleet::view::allow::Answer {
    match a {
        Action::Prompt(a, _) => a,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_prompt_is_allowed_only_by_going_there() {
    let (mut p, f) = waiting_prompt((104, 52));
    let want = "\
 ? images wants to run a command                                                            images   40m
   npm install sharp
   It says: Install the library that makes the pictures smaller

   Allow once
   Deny   type on it to say why
";
    p.has(want);
    assert!(
        p.says()
            .starts_with("↓ to choose · → opens the session images"),
        "{}",
        p.says()
    );
    // Nothing is picked, and no number answers it.
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    assert_eq!(p.key(KeyCode::Char('1')), Action::None);
    assert_eq!(p.page().words.field.text, "1");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.ctrl('u');
    // Something was typed, so ↓ leads to the no.
    p.key(KeyCode::Down);
    assert!(p.says().starts_with("enter to deny"), "{}", p.says());
    p.key(KeyCode::Up);
    p.has(" ❯ Allow once\n");
    assert!(p.says().starts_with("enter to allow once"));
    let a = answer(p.key(KeyCode::Enter));
    assert_eq!(
        (a.session.as_str(), a.id.as_str(), a.allow),
        ("s-images", "p1", true)
    );
    assert_eq!(a.digest, "digest-p1");
    p.has("✓ images wants to run a command  Allow once");
    p.has("on its way");
    assert_eq!(p.key(KeyCode::Enter), Action::None, "once");
    p.app.ask_answered(&a, "images", Outcome::Taken, p.now);
    p.has("✓ images wants to run a command  allowed, it runs");
    p.app.set_snapshot(f);
    p.hasnt("to answer");
}

/// Words that were meant for somebody never end in a yes.
#[test]
fn typing_takes_a_picked_allow_away() {
    let (mut p, _) = waiting_prompt((104, 52));
    p.key(KeyCode::Down);
    p.has("❯ Allow once");
    p.write("no wait");
    p.hasnt("❯ Allow");
    let sent = p.key(KeyCode::Enter);
    assert!(matches!(sent, Action::Page(Do::Say { .. })), "{sent:?}");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    // With words in the field ↓ never stands on Allow.
    let (mut p, _) = waiting_prompt((104, 52));
    p.key(KeyCode::Down);
    p.app.page_paste("a paste", p.now);
    p.screen();
    for _ in 0..4 {
        p.key(KeyCode::Up);
        assert_ne!(
            p.page().at,
            Spot::Choice(Key::Prompt("s-images".into(), "p1".into()), 1)
        );
    }
    // In one go with other keys, as in a paste that looks like typing.
    let (mut p, _) = waiting_prompt((104, 52));
    let key = |p: &mut Page_, c| {
        p.app
            .handle_key(KeyEvent::new(c, KeyModifiers::NONE), p.now)
    };
    key(&mut p, KeyCode::Down);
    assert_eq!(key(&mut p, KeyCode::Enter), Action::None);
    p.has("not sent: enter again");
}

#[test]
fn words_on_deny_go_with_it() {
    let (mut p, _) = waiting_prompt((104, 52));
    p.key(KeyCode::Down);
    p.key(KeyCode::Down);
    p.write("use the one we have, 2.0");
    p.has(" ❯ Deny  use the one we have, 2.0");
    assert!(p.says().starts_with("enter to deny with these words"));
    // Kept over a look elsewhere, and Allow can't be picked beside them.
    p.key(KeyCode::Up);
    p.has("Allow once   not with words for a Deny");
    p.key(KeyCode::Down);
    let a = answer(p.key(KeyCode::Enter));
    assert_eq!(
        (a.allow, a.words.as_deref()),
        (false, Some("use the one we have, 2.0"))
    );
    // It didn't get there: it waits again, with the words.
    let why = Outcome::NotSent("the fleet server can't be reached.".into());
    p.app.ask_answered(&a, "images", why, p.now);
    p.has("1 to answer");
    p.has("not sent, the fleet server can't be reached.");
    p.key(KeyCode::Up);
    p.key(KeyCode::Enter);
    p.read_prompt(install("p1"));
    p.has("Deny  use the one we have, 2.0");
}

/// All of the call was in view before Allow can be picked, also in a small window.
#[test]
fn a_long_call_is_read_to_its_end_first() {
    let mut f = able();
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = page_of(f, (80, 24));
    let command: Vec<String> = (1..=40).map(|n| format!("echo {n}")).collect();
    p.read_prompt(prompt("p1", "Bash", &[("command", &command.join("\n"))]));
    p.has("Allow once   after the last line");
    p.has("of 40");
    assert!(p.says().starts_with("↓ to read on"));
    let allow = Spot::Choice(Key::Prompt("s-images".into(), "p1".into()), 1);
    for n in 0..100 {
        p.key(KeyCode::Down);
        if p.page().at == allow {
            break;
        }
        assert!(n < 99, "{}", p.screen());
    }
    p.has("40 echo 40");
    let a = answer(p.key(KeyCode::Enter));
    assert!(a.allow);
}

#[test]
fn what_can_not_be_allowed_can_be_denied() {
    let mut f = able();
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = page_of(f, (104, 40));
    let mut hidden = install("p1");
    (hidden.allowable, hidden.gap) = (false, Some(PromptGap::Hidden));
    p.read_prompt(hidden);
    p.has("Something in it looks like a password or key and is hidden");
    p.hasnt("Allow once");
    assert!(p.says().starts_with("↓ to deny"));
    p.key(KeyCode::Down);
    assert!(!answer(p.key(KeyCode::Enter)).allow);
}

/// Each prompt of a session is a row of its own, and an answer closes only its own.
#[test]
fn a_prompt_that_goes_takes_the_pick_with_it() {
    let (mut p, mut f) = waiting_prompt((104, 52));
    p.key(KeyCode::Down);
    p.has("❯ Allow once");
    at_prompts(&mut f, "images", &["p2"]);
    p.app.set_snapshot(f.clone());
    // `enter` lands on nothing that could say yes.
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("– images wants to run a command  no longer waits for you");
    p.has("? images wants your permission");
    p.key(KeyCode::Down);
    p.key(KeyCode::Enter);
    p.read_prompt(install("p2"));
    p.key(KeyCode::Down);
    assert_eq!(answer(p.key(KeyCode::Enter)).id, "p2");
}

/// After another session was on the screen nothing is picked any more.
#[test]
fn a_look_elsewhere_takes_the_pick_away() {
    let (mut p, _) = waiting_prompt((104, 52));
    p.key(KeyCode::Down);
    p.app.ask_unseen();
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.hasnt("❯ Allow");
    // Out of the window it wasn't there either.
    p.key(KeyCode::Down);
    p.has("❯ Allow once");
    for _ in 0..12 {
        p.app.page_mouse(MouseEventKind::ScrollDown, None, p.now);
    }
    p.size.1 = 20;
    p.screen();
    p.app.lists.page.as_mut().unwrap().view.loose.set(true);
    p.app.lists.page.as_mut().unwrap().view.top.set(40);
    p.app.lists.page.as_mut().unwrap().view.anchor.replace(None);
    p.screen();
    assert_eq!(p.key(KeyCode::Enter), Action::None);
}

/// Whatever the size: no panic, and the choices are there or it says why not.
#[test]
fn dialogs_and_prompts_fit_every_window() {
    for (w, h) in [
        (20, 10),
        (34, 6),
        (50, 16),
        (59, 19),
        (60, 20),
        (80, 24),
        (200, 30),
    ] {
        let (mut p, _) = waiting_prompt_at((w, h));
        for _ in 0..12 {
            p.key(KeyCode::Down);
            p.screen();
        }
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
        let mut p = page_of(f, (w, h));
        p.read(vec![note(), colour()]);
        for c in ['1', '2'] {
            p.key(KeyCode::Char(c));
        }
        p.key(KeyCode::Enter);
        if h >= 16 {
            p.has("question 2 of 2");
        }
    }
}

fn waiting_prompt_at(size: (u16, u16)) -> (Page_, Snapshot) {
    let mut f = able();
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = page_of(f.clone(), size);
    p.read_prompt(install("p1"));
    (p, f)
}

/// What goes over the wire is what the machine compares.
#[test]
fn the_reply_fits_what_the_machine_checks() {
    let raw = json!([{"question": "Which of these go into the release note?", "multiSelect": true,
        "options": [{"label": "Order mails no longer go out twice"},
            {"label": "The right total with 2 coupons"}, {"label": "Smaller pictures"}]}]);
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![note()]);
    p.key(KeyCode::Char('1'));
    p.quick(KeyCode::Char('3'));
    p.quick(KeyCode::Enter);
    let r = p.held().remove(0).reply.unwrap();
    let masked = crate::fleet::claude::peek::questions(&json!({"questions": raw}));
    let said = crate::fleet::dialog::Said {
        answers: &r.answers,
        shown: Some(&r.shown),
    };
    assert_eq!(said.of(&raw, &masked).unwrap().len(), 1);
    let command = Command::Answer {
        session_id: r.session,
        dialog: r.dialog,
        answers: r.answers,
        images: Vec::new(),
        send_id: Some(r.send_id.clone()),
        tried_ms_ago: None,
        text: None,
        one_text: false,
        shown: Some(r.shown),
    };
    assert!(serde_json::to_string(&command).is_ok());
    assert!(r.send_id.len() <= 64);
}

// The row over the chat.

pub(super) fn row_text(chat: &chat::Chat, cols: u16) -> String {
    let mut p = vt100::Parser::new(2.try_into().unwrap(), cols.try_into().unwrap(), 0);
    p.process(&chat.row(cols));
    let ground = p.screen().cell(0, cols - 1).unwrap().bgcolor();
    assert_ne!(ground, vt100::Color::Default, "all of its width");
    let row = p.screen().rows(0, cols).next();
    row.unwrap().trim_end().to_owned()
}

/// A prompt that was answered just before is still in the fleet's list for a moment.
#[test]
fn the_chats_row_leaves_out_what_was_just_answered() {
    let (mut p, f) = waiting_prompt((104, 52));
    let own = f.sessions[0].clone();
    let count = |p: &Page_| row_text(&p.app.chat(&own).unwrap(), 104);
    assert!(count(&p).contains("1 to answer"));
    p.key(KeyCode::Down);
    let a = answer(p.key(KeyCode::Enter));
    assert!(!count(&p).contains("to answer"));
    p.app.ask_answered(&a, "images", Outcome::Taken, p.now);
    p.app.set_snapshot(f);
    assert!(!count(&p).contains("to answer"));
}

#[test]
fn the_chats_row_counts_what_waits_as_the_page_does() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = Page_::open(&day(), (104, 52));
    p.app.set_snapshot(f.clone());
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    let head = p.screen();
    let head = head.lines().next().unwrap().to_owned();
    let s = |f: &Snapshot, n: &str| {
        let id = format!("s-{n}");
        let its = f.sessions.iter().find(|s| s.info.session_id == id);
        its.unwrap().clone()
    };
    assert!(
        p.app.chat(&s(&f, "cart")).is_none(),
        "only over its own chat"
    );
    let mut chat = p.app.chat(&s(&f, "assistant")).unwrap();
    let row = row_text(&chat, 104);
    assert!(row.starts_with(" shop · the assistant's chat  "), "{row}");
    assert!(row.ends_with("8 to answer   ← back to the list"), "{row}");
    assert!(head.contains("8 to answer"), "{head}");
    // Opened from another session, the way back leads there.
    p.app.trail = vec!["s-cart".into()];
    assert!(p.app.chat(&s(&f, "assistant")).is_none());
    p.app.trail.clear();
    // What changes meanwhile.
    goes_on(&mut f, "sale");
    chat.came(Some(f.clone()), None);
    assert!(row_text(&chat, 104).contains("7 to answer"));
    let mut l = day();
    l["rev"] = json!(6);
    l["questions"] = json!({});
    goes_on(&mut f, "images");
    chat.came(Some(f), Read::of(&l, NOW).ok());
    let row = row_text(&chat, 104);
    assert!(!row.contains("to answer"), "{row}");
    assert!(row.ends_with("  ← back to the list"));
    // Where there is less room.
    chat.came(Some(able()), Read::of(&day(), NOW).ok());
    let narrow = [(48, "to the list"), (30, "← back"), (20, "")];
    for (cols, end) in narrow {
        let row = row_text(&chat, cols);
        assert!(
            row.contains("to answer") && row.trim_end().ends_with(end),
            "{row}"
        );
    }
}

// What a review found.

/// The hook beside the dialog goes for a moment (its agent starts again): what is typed stays that
/// answer, goes nowhere, and least of all to the assistant.
#[test]
fn words_for_a_session_stay_its_own_while_it_takes_no_answer() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which of these?", 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![note()]);
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Down);
    p.key(KeyCode::Down);
    p.write("blue but not ");
    let mut without = f.clone();
    of(&mut without, "sale").info.dialog_hook = None;
    p.app.set_snapshot(without);
    p.write("the dark one");
    p.has("4 ✎ blue but not the dark one");
    p.has("Its session takes no answer from here right now: → opens it.");
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("not sent: its session takes no answer from here right now");
    p.key(KeyCode::Up);
    assert_eq!(p.key(KeyCode::Enter), Action::None);
    p.has("4 ✎ blue but not the dark one");
    assert!(p.app.lists.held.is_empty() && p.page().words.said.is_empty());
    p.app.set_snapshot(f);
    p.hasnt("right now: →");
    p.key(KeyCode::Enter);
    let sent = p.held();
    let a = &sent[0].reply.as_ref().unwrap().answers[0];
    assert_eq!(a.picked, ["The right total with 2 coupons"]);
    assert_eq!(a.words.as_deref(), Some("blue but not the dark one"));
}

/// The fleet's list had the question before the machine said it: the answer to that moves nothing.
#[test]
fn a_dialog_read_late_leaves_the_cursor() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    let (s, id) = p.app.dialog_wanted(p.now).unwrap();
    let q = OpenQuestion {
        tool_use_id: "d1".into(),
        questions: vec![colour()],
        at: None,
    };
    of(&mut f, "sale").info.question = Some(q.clone());
    p.app.set_snapshot(f);
    // It came up only now, by the clock.
    assert!(p.page().came_up.unwrap().elapsed() < Duration::from_secs(1));
    p.key(KeyCode::Char('3'));
    p.write("bl");
    p.app.dialog_read(&s, &id, Ok(peek(q, vec![])), p.now);
    p.write("ue");
    p.has("3 ✎ blue");
    assert!(p.page().words.field.is_empty());
}

/// A choice that is too long for the window says that there is more, and can be shown whole.
#[test]
fn a_long_choice_is_never_cut_off_without_a_word() {
    let mut q = colour();
    q.options[0].description = Some(format!(
        "{}and it deletes everything",
        "so it goes on ".repeat(60)
    ));
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (60, 14));
    p.read(vec![q]);
    p.has("❯ ▸ Show all of it, ");
    p.has("…\n");
    p.hasnt("and it deletes everything");
    p.key(KeyCode::Enter);
    p.has("↓ more of this question");
    p.size.1 = 40;
    p.has("and it deletes everything");
    p.hasnt("more of this question");
}

/// Its call was written meanwhile: the same dialog goes by another id, and stays one question.
#[test]
fn a_dialog_whose_id_becomes_the_real_one_is_the_same_question() {
    let text = "Which colour for the sale banner?";
    let mut f = able();
    at_dialog(&mut f, "sale", "unwritten:1", text, 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('3'));
    p.write("blue");
    let mut real = f.clone();
    at_dialog(&mut real, "sale", "toolu_1", text, 8 * MINUTE);
    p.app.set_snapshot(real.clone());
    p.hasnt("no longer waits");
    p.write("ish");
    p.has("3 ✎ blueish");
    p.key(KeyCode::Enter);
    assert_eq!(p.held()[0].reply.as_ref().unwrap().dialog, "toolu_1");
    // While its answer is held, and on its way.
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let sent = p.held().remove(0);
    p.app.set_snapshot(real);
    p.hasnt("to answer");
    p.app.answer_sent(&sent, Ok(0), p.now);
    p.hasnt("to answer");
    assert!(p.app.lists.held.is_empty());
    // One that asks something else is another one.
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    at_dialog(&mut f, "sale", "toolu_2", "Delete the old ones?", MINUTE);
    p.app.set_snapshot(f);
    p.has("no longer waits for you");
    assert_eq!(p.page().open, None);
}

/// An earlier answer that was changed and left without `enter` is asked again, with the change.
#[test]
fn a_changed_answer_needs_its_enter_again() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![
        colour(),
        note(),
        ask("How long?", false, &[("A week", ""), ("A month", "")]),
    ]);
    let step = |p: &mut Page_, i| {
        p.app.lists.page.as_mut().unwrap().at =
            Spot::Step(Key::Dialog("s-sale".into(), "d1".into()), i);
        p.key(KeyCode::Enter);
    };
    p.key(KeyCode::Char('3'));
    p.write("blue");
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    // A look alone changes nothing.
    step(&mut p, 0);
    step(&mut p, 1);
    p.has("✓ Which colour for the sale banner?  blue");
    step(&mut p, 0);
    p.key(KeyCode::Char('3'));
    p.write(", or white");
    step(&mut p, 1);
    p.hasnt("✓ Which colour");
    p.key(KeyCode::Char('2'));
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    p.has("? Which colour for the sale banner?   question 1 of 3");
    p.has("3 ✎ blue, or white");
    p.key(KeyCode::Char('3'));
    p.key(KeyCode::Enter);
    let sent = p.held();
    let a = &sent[0].reply.as_ref().unwrap().answers;
    assert_eq!(a[0].words.as_deref(), Some("blue, or white"));
    assert_eq!(a[1].picked.len(), 2);
}

/// A dialog that ends while its page is closed gives the words back, and keeps nothing else.
#[test]
fn what_was_begun_in_a_dialog_that_is_over_is_not_lost_nor_kept_for_ever() {
    let mut l = day();
    l["questions"] = json!({});
    let away = |words: bool| {
        let mut f = able();
        at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
        let mut p = page_of(f.clone(), (104, 52));
        p.read(vec![colour(), note()]);
        p.key(KeyCode::Char(if words { '3' } else { '1' }));
        if words {
            p.write("blue");
        }
        p.key(KeyCode::Enter);
        p.quick(KeyCode::Esc);
        p.quick(KeyCode::Esc);
        p.app.page_left(false);
        assert!(!p.app.page_settled());
        goes_on(&mut f, "sale");
        p.app.set_snapshot(f);
        p
    };
    assert!(
        away(false).app.page_settled(),
        "a pick alone holds nothing up"
    );
    let mut p = away(true);
    assert!(!p.app.page_settled());
    let own = p.app.snap.sessions[0].clone();
    p.app.open_page(&own);
    p.come(&l);
    assert_eq!(p.page().words.field.text, "blue");
    p.has("what you wrote is in the field");
    assert!(p.page().words.asks.is_empty());
    // Written once, it is there once.
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour(), note()]);
    p.key(KeyCode::Char('3'));
    p.write("blue");
    p.key(KeyCode::Enter);
    p.app.lists.page.as_mut().unwrap().at =
        Spot::Step(Key::Dialog("s-sale".into(), "d1".into()), 0);
    p.key(KeyCode::Enter);
    goes_on(&mut f, "sale");
    p.app.set_snapshot(f);
    assert_eq!(p.page().words.field.text, "blue");
}

/// What a session asks is not the assistant's Markdown.
#[test]
fn a_dialogs_text_is_shown_as_it_stands() {
    let mut q = colour();
    q.question = "Remove src/**/*.log and build/**\n#690 goes first\nWhich one?".into();
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which one?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![q]);
    p.has("Remove src/**/*.log and build/**");
    p.has("#690 goes first");
}

/// The id changes while the page is closed, or just after the answer: it stays the same question.
#[test]
fn a_dialog_is_followed_to_its_real_id_also_while_its_page_is_closed() {
    let text = "Which colour for the sale banner?";
    let mut l = day();
    l["questions"] = json!({});
    let at = |id: &str| {
        let mut f = able();
        at_dialog(&mut f, "sale", id, text, 8 * MINUTE);
        f
    };
    let away = |p: &mut Page_| {
        while p.app.on_page() {
            p.quick(KeyCode::Esc);
        }
        p.app.set_snapshot(at("toolu_1"));
        let own = p.app.snap.sessions[0].clone();
        p.app.open_page(&own);
        p.come(&l);
    };
    // Begun.
    let mut p = page_of(at("unwritten:1"), (104, 52));
    p.read(vec![colour(), note()]);
    p.key(KeyCode::Char('3'));
    p.write("blue");
    p.key(KeyCode::Enter);
    away(&mut p);
    p.has("✓ Which colour for the sale banner?  blue");
    assert!(p.page().words.field.is_empty());
    // Held.
    let mut p = page_of(at("unwritten:1"), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    away(&mut p);
    p.hasnt("to answer");
    let sent = p.held().remove(0);
    p.app.answer_sent(&sent, Ok(0), p.now);
    p.hasnt("to answer");
    // Its call is written only once it was answered.
    let mut p = page_of(at("unwritten:1"), (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let sent = p.held().remove(0);
    p.app.answer_sent(&sent, Ok(0), p.now);
    p.app.set_snapshot(at("toolu_1"));
    p.hasnt("to answer");
    p.has("✓ Which colour for the sale banner?  Red");
    // Asked once more after a while, it is a question.
    let long_ago = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
    p.app
        .lists
        .just
        .values_mut()
        .for_each(|(at, _)| *at = long_ago);
    p.app.set_snapshot(at("toolu_1"));
    p.has("1 to answer");
}

/// So that no assistant closes a dialog that the owner began to answer on the page.
#[test]
fn a_dialog_begun_on_the_page_is_one_the_server_hears_of() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f, (104, 52));
    p.read(vec![colour(), note()]);
    assert_eq!(p.app.answers_begun(), [], "only looked at");
    let its = [("s-sale".to_owned(), "d1".to_owned())];
    p.key(KeyCode::Char('2'));
    assert_eq!(p.app.answers_begun(), its);
    p.key(KeyCode::Enter);
    p.quick(KeyCode::Esc);
    p.quick(KeyCode::Esc);
    assert!(!p.app.on_page());
    assert_eq!(p.app.answers_begun(), its, "also once the page is left");
}

/// A dialog that the assistant closed says so in its row, with why.
#[test]
fn a_dialog_that_the_assistant_closed_says_who_and_why() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour()]);
    goes_on(&mut f, "sale");
    p.app.set_snapshot(f);
    let mut l = day();
    l["questions"] = json!({});
    l["rev"] = json!(6);
    l["closed"] = json!([{"session": "s-sale", "name": "Shop: sale", "dialog": "d1", "sure": true,
        "asked": "Which colour?", "why": "there is no sale", "at": NOW}]);
    p.come(&l);
    p.has("closed by the assistant, no longer needed: there is no sale");
    let screen = p.screen();
    assert_eq!(
        screen.matches("closed by the assistant").count(),
        1,
        "{screen}"
    );
}

/// Edited since, a text is given back as it is now, once; and what is under a narrow window is said.
#[test]
fn an_edited_text_comes_back_once_and_a_narrow_window_says_there_is_more() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 52));
    p.read(vec![colour(), note()]);
    p.key(KeyCode::Char('3'));
    p.write("blue");
    p.key(KeyCode::Enter);
    p.app.lists.page.as_mut().unwrap().at =
        Spot::Step(Key::Dialog("s-sale".into(), "d1".into()), 0);
    p.key(KeyCode::Enter);
    p.key(KeyCode::Char('3'));
    p.write(", or white");
    let mut over = f.clone();
    goes_on(&mut over, "sale");
    p.app.set_snapshot(over);
    assert_eq!(p.page().words.field.text, "blue, or white");
    let many: Vec<String> = (1..=9).map(|n| format!("Option {n}")).collect();
    let many: Vec<(&str, &str)> = many.iter().map(|o| (o.as_str(), "")).collect();
    let mut p = page_of(f, (40, 14));
    p.read(vec![ask("Which one?", false, &many)]);
    p.has("↓ more of this question");
}

/// Each dialog of a session has its own end.
#[test]
fn only_the_dialog_that_was_closed_says_so() {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "Which colour?", 8 * MINUTE);
    let mut p = page_of(f.clone(), (104, 60));
    p.read(vec![colour()]);
    at_dialog(&mut f, "sale", "d2", "Which size?", 8 * MINUTE);
    p.app.set_snapshot(f.clone());
    goes_on(&mut f, "sale");
    p.app.set_snapshot(f);
    let mut l = day();
    l["questions"] = json!({});
    l["rev"] = json!(6);
    l["closed"] = json!([{"session": "s-sale", "name": "Shop: sale", "dialog": "d2", "sure": true,
        "asked": "Which size?", "why": "there is one size", "at": NOW}]);
    p.come(&l);
    p.has("Which colour?  no longer waits for you");
    let screen = p.screen();
    assert_eq!(
        screen.matches("closed by the assistant").count(),
        1,
        "{screen}"
    );
}

/// Refused, it still waits, also under an id that stands in.
#[test]
fn a_refused_answer_leaves_the_dialog_waiting() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "unwritten:1",
        "Which colour for the sale banner?",
        8 * MINUTE,
    );
    let mut p = page_of(f, (104, 52));
    p.read(vec![colour()]);
    p.key(KeyCode::Char('1'));
    p.key(KeyCode::Enter);
    let sent = p.held().remove(0);
    p.app
        .answer_sent(&sent, Err(refused(409, Some("not_as_shown"))), p.now);
    p.has("1 to answer");
    p.hasnt("no longer waits");
}

/// What another machine says is never taken on trust: a dialog without questions, or with a part that
/// is hidden here.
#[test]
fn an_empty_dialog_and_a_hidden_part_do_no_harm() {
    let mut f = able();
    at_dialog(
        &mut f,
        "sale",
        "unwritten:1",
        "Use key abc123 for it?",
        8 * MINUTE,
    );
    let empty = OpenQuestion {
        tool_use_id: "unwritten:1".into(),
        questions: Vec::new(),
        at: None,
    };
    of(&mut f, "sale").info.question = Some(empty);
    let mut p = page_of(f.clone(), (104, 52));
    p.app.set_snapshot(f.clone());
    of(&mut f, "sale").info.question = None;
    p.app.set_snapshot(f.clone());
    p.read(vec![ask(
        "Use key ••• for it?",
        false,
        &[("Yes", ""), ("No", "")],
    )]);
    p.key(KeyCode::Char('3'));
    p.write("later");
    at_dialog(
        &mut f,
        "sale",
        "toolu_1",
        "Use key abc123 for it?",
        8 * MINUTE,
    );
    p.app.set_snapshot(f);
    p.has("3 ✎ later");
}

/// What a session wrote for its question about the prices, with what it names.
pub fn prices() -> (Question, Belongs) {
    let file = |label: &str, target: &str| File {
        label: label.into(),
        target: target.into(),
        ..File::default()
    };
    let q = ask(
        "May the sale prices go live on Monday, as in my list above?",
        false,
        &[
            ("Yes", "The shop changes them on Monday at 6:00."),
            ("Only the shoes", "The jackets keep their price."),
        ],
    );
    let said = "Here is what changes in the sale:\n\n| Article | Now | Sale | Left in stock |\n|---|---|---|---|\n\
        | Running shoes | 89.00 | **69.00** | 140 |\n| Rain jacket | 120.00 | **95.00** | 32 |\n\n\
        - The shoes make room for the spring ones, which come on the 20th.\n\
        - The jackets sold badly since October. Below 90.00 each would be sold at a loss.\n\n\
        How it looks: [the sale page](/w/shop/sale.png). All prices: [prices.md](/w/shop/prices.md).\n\n\
        Shall I set them live?";
    let shown = vec![
        file("the sale page", "/w/shop/sale.png"),
        file("prices.md", "/w/shop/prices.md"),
    ];
    let belongs = Belongs {
        said: said.into(),
        at: Some(NOW - 9 * MINUTE),
        shown,
    };
    (q, belongs)
}

fn at_prices(size: (u16, u16), belongs: Vec<Belongs>) -> Page_ {
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "May the sale prices", 8 * MINUTE);
    let mut p = page_of(f, size);
    p.read_with(vec![prices().0], belongs);
    p
}

/// The row of the screen that has `text`.
fn row(p: &mut Page_, text: &str) -> usize {
    let s = p.screen();
    let at = s.lines().position(|l| l.contains(text));
    at.unwrap_or_else(|| panic!("{text:?} is not in\n{s}"))
}

#[test]
fn a_question_has_the_message_that_belongs_to_it_under_it() {
    let mut p = at_prices((104, 52), vec![prices().1]);
    let all = [
        "? May the sale prices go live on Monday",
        "│ Here is what changes in the sale:",
        "│ Running shoes  89.00   69.00  140",
        "│ - The jackets sold badly",
        "│ How it looks: the sale page. All prices: prices.md.",
        "│ Shall I set them live?",
        "▣ See 1 picture and 1 file: the sale page, prices.md",
        "1 Yes",
        "3 ✎ In my own words",
    ];
    let at: Vec<usize> = all.iter().map(|t| row(&mut p, t)).collect();
    assert!(at.is_sorted(), "{at:?}");
    p.hasnt("Show all of it");
    p.hasnt("/w/shop");
    // Nothing belongs to it: nothing is said of that.
    for none in [vec![], vec![Belongs::default()]] {
        let mut p = at_prices((104, 52), none);
        p.has("1 Yes");
        p.hasnt("│");
        p.hasnt("▣");
    }
}

#[test]
fn a_long_message_opens_on_a_press_and_leaves_the_choices_in_sight() {
    for size in [(104, 30), (80, 24), (56, 24), (44, 18)] {
        let mut long = prices().1;
        long.said += &"\n\nAnother line about the sale.".repeat(30);
        long.said += "\n\nThis is its end.";
        let mut p = at_prices(size, vec![long]);
        p.has("▸ Show all of it, ");
        p.has("In my own words");
        p.hasnt("This is its end.");
        let more = row(&mut p, "▸ Show all of it, ");
        let over = p.screen().lines().nth(more - 1).unwrap().to_owned();
        assert_ne!(over.trim(), "│", "it stops at a blank row");
        let press = p.page().at.clone();
        assert!(matches!(press, Spot::All(_)), "{size:?}: {press:?}");
        p.key(KeyCode::Enter);
        p.hasnt("Show all of it");
        let read = p.app.lists.page.as_ref().unwrap();
        let read = rows::Builder::new(
            &p.app,
            read,
            read.read.as_ref().unwrap(),
            (100, 40, 44),
            p.now,
            NOW,
        );
        let all = read.build().0;
        let mut all = all.iter().map(|r| r.line.to_string());
        assert!(all.any(|l| l.contains("This is its end.")));
    }
}

#[test]
fn its_pictures_and_files_open_in_the_browser() {
    let mut p = at_prices((104, 52), vec![prices().1]);
    let there = (0..5).any(|_| {
        let there = matches!(p.page().at, Spot::Pictures(_));
        if !there {
            p.key(KeyCode::Down);
        }
        there
    });
    assert!(there, "{:?}", p.page().at);
    let Action::Answer(Of::Dialog {
        session, dialog, ..
    }) = p.key(KeyCode::Enter)
    else {
        panic!("nothing opens");
    };
    assert_eq!((session.as_str(), dialog.as_str()), ("s-sale", "d1"));
}

/// A picture that only GitHub has is opened there, not asked of the machine.
#[test]
fn a_picture_on_the_web_is_a_link() {
    let mut its = prices().1;
    its.shown.truncate(1);
    let url = "https://github.com/shop/shop/blob/main/sale.png";
    its.shown[0].target = url.into();
    let mut p = at_prices((104, 52), vec![its]);
    p.has("▣ See the file: the sale page");
}

/// The fleet's list has a question that is not written yet: what belongs to it is asked for too.
#[test]
fn what_belongs_comes_after_a_question_that_was_there_first() {
    let (q, its) = prices();
    let mut f = able();
    at_dialog(&mut f, "sale", "d1", "May the sale prices", 8 * MINUTE);
    let q = OpenQuestion {
        tool_use_id: "d1".into(),
        questions: vec![q],
        at: None,
    };
    of(&mut f, "sale").info.question = Some(q.clone());
    let mut p = page_of(f, (104, 52));
    p.has("1 Yes");
    p.key(KeyCode::Char('3'));
    p.write("bl");
    let (s, id) = p.app.dialog_wanted(p.now).expect("it is asked for");
    p.app.dialog_read(&s, &id, Ok(peek(q, vec![its])), p.now);
    // It moved the choices: an enter meant for what stood there before sends nothing.
    p.quick(KeyCode::Enter);
    assert!(p.app.lists.held.is_empty());
    p.write("ue");
    p.has("│ Here is what changes in the sale:");
    p.has("3 ✎ blue");
    assert_eq!(p.app.dialog_wanted(p.now), None, "once");
}
