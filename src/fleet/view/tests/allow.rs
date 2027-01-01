//! Allow and Deny under a permission prompt ([`super::super::allow`]), as they are drawn and as the
//! keys go.

use serde_json::{json, Value};

use super::super::allow::{Answer, Choice, Outcome};
use super::super::app::{Action, Pointer};
use super::super::upgrade::{Newer, STILL};
use super::*;
use crate::fleet::prompt;
use crate::fleet::proto::{
    capability, server_capability, AskedBefore, PermissionPrompt, PromptGap, SessionNews,
};

/// A fleet with a prompt in each of three sessions: `p-cards`, `p-checkout` and `p-search`.
struct Rig {
    app: App,
    now: Instant,
    size: (u16, u16),
}

fn waiting(name: &str) -> FleetSession {
    let mut s = sess("mini-2", name, SessionState::Blocked, 60, "approve Bash");
    s.info.session_id = name.to_lowercase();
    s.info.status = Some(SessionStatus::Waiting);
    s.info.waiting_for = Some("permission prompt".into());
    s.info.prompt_hooks = vec![format!("p-{}", s.info.session_id)];
    s.info.cwd = "/home/me/shop".into();
    s.info.project_dir = s.info.cwd.clone();
    s
}

fn snap() -> Snapshot {
    let mut mini = machine("mini-2", "mini-2.local", true);
    mini.capabilities = vec![capability::PROMPT_ANSWERS.into()];
    mini.user = "me".into();
    Snapshot {
        machines: vec![mini],
        sessions: ["Cards", "Checkout", "Search"].map(waiting).to_vec(),
        server_capabilities: vec![server_capability::PROMPT_ANSWERS.into()],
        ..Snapshot::default()
    }
}

fn call(tool: &str, input: Value) -> Value {
    json!({"session_id": "s", "cwd": "/home/me/shop", "permission_mode": "default",
        "hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": input})
}

fn bash(command: &str) -> Value {
    call("Bash", json!({ "command": command }))
}

fn script() -> String {
    let line = |n: usize| match n {
        23 | 31 => format!("rm -rf \"$OUT/{n}\""),
        n => format!("echo line-{n}"),
    };
    (1..=40).map(line).collect::<Vec<_>>().join("\n")
}

impl Rig {
    fn of(snap: Snapshot, size: (u16, u16)) -> Rig {
        let mut app = App::new(None);
        app.connected = true;
        app.set_snapshot(snap);
        app.width = size.0;
        app.select(&RowId::Session("cards".into()));
        let now = Instant::now();
        Rig { app, now, size }
    }

    /// The box open on the prompt of the first session, which asks `hook`, and there for a while.
    fn asks(hook: &Value, size: (u16, u16)) -> Rig {
        let mut r = Rig::of(snap(), size);
        r.key(KeyCode::Char(' '));
        r.answers_with(hook);
        r.rest();
        r
    }

    fn prompt(id: &str, hook: &Value) -> PermissionPrompt {
        prompt::shown(hook, id, NOW - 60_000).unwrap()
    }

    /// The server's answer to what the view asks for next: another of the session's prompts, too.
    fn answers_with(&mut self, hook: &Value) {
        self.answers(|id| Rig::prompt(id, hook));
    }

    fn answers(&mut self, prompt: impl Fn(&str) -> PermissionPrompt) {
        let (_, id) = self.app.ask_wanted(self.now).expect("it asks");
        let all = vec![Rig::prompt("p-other", &bash("other")), prompt(&id)];
        self.app.ask_read(&id, Ok(all), self.now);
    }

    /// Keys as a terminal sends `text`, `apart` from each other and with a frame after each, or all at
    /// once with none.
    fn types(&mut self, text: &str, apart: Option<u64>) -> Vec<Action> {
        let mut out = Vec::new();
        for c in text.chars() {
            out.push(self.press(match c {
                '\t' => KeyCode::Tab,
                '\n' => KeyCode::Enter,
                c => KeyCode::Char(c),
            }));
            if let Some(ms) = apart {
                self.screen();
                self.now += Duration::from_millis(ms);
            }
        }
        out
    }

    fn buffer(&self) -> ratatui::buffer::Buffer {
        let (w, h) = self.size;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| drop(render(f, &self.app, self.now, NOW)))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn screen(&self) -> String {
        let buf = self.buffer();
        let row = |y| (0..self.size.0).map(|x| buf[(x, y)].symbol()).collect();
        let rows: Vec<String> = (0..self.size.1).map(row).collect();
        rows.join("\n")
    }

    /// The box's own rows, without its border.
    fn boxed(&self) -> Vec<String> {
        let screen = self.screen();
        let rows = screen.lines().filter_map(|l| l.strip_prefix("│ "));
        rows.map(|l| l.trim_end_matches('│').trim_end().to_owned())
            .collect()
    }

    fn footer(&self) -> String {
        let screen = self.screen();
        screen.lines().last().unwrap().trim().to_owned()
    }

    /// Drawn, and long enough for the owner to have seen it.
    fn rest(&mut self) {
        self.screen();
        self.now += Duration::from_millis(600);
    }

    /// One key, with no frame drawn after it.
    fn press(&mut self, code: KeyCode) -> Action {
        self.app
            .handle_key(KeyEvent::new(code, KeyModifiers::NONE), self.now)
    }

    /// One key, and what it changed drawn.
    fn key(&mut self, code: KeyCode) -> Action {
        let a = self.press(code);
        self.screen();
        a
    }

    fn sent(&mut self, code: KeyCode) -> Answer {
        match self.key(code) {
            Action::Prompt(a, _) => a,
            a => panic!("nothing was sent: {a:?}\n{}", self.screen()),
        }
    }

    fn has(&self, text: &str) -> bool {
        self.boxed().join(" ").contains(text)
    }

    fn picked(&self) -> Option<String> {
        let rows = self.boxed();
        rows.iter()
            .find_map(|l| l.strip_prefix("❯ ").map(str::to_owned))
    }

    /// Take the prompt `id` off the list, as when it was answered.
    fn gone(&mut self, session: &str, then: impl Fn(&mut SessionInfo)) {
        let mut s = self.app.snap.clone();
        for x in s
            .sessions
            .iter_mut()
            .filter(|s| s.info.session_id == session)
        {
            x.info.prompt_hooks.clear();
            x.info.status = Some(SessionStatus::Busy);
            x.info.state = SessionState::Working;
            x.info.waiting_for = None;
            then(&mut x.info);
        }
        self.app.set_snapshot(s);
    }
}

#[test]
fn a_short_command_looks_like_this() {
    let mut hook = bash("./gradlew :app:testDebugUnitTest --tests '*CardTest*'");
    hook["tool_input"]["description"] = json!("Run the card tests");
    let mut r = Rig::of(snap(), (49, 40));
    r.key(KeyCode::Char(' '));
    let (_, id) = r.app.ask_wanted(r.now).unwrap();
    let mut p = Rig::prompt(&id, &hook);
    p.asked_before = Some(AskedBefore {
        times: 1,
        allowed_at: Some(NOW - 240_000),
    });
    r.app.ask_read(&id, Ok(vec![p]), r.now);
    let want = "\
Cards wants to run a command           1 of 3
same as you allowed 4m ago

./gradlew :app:testDebugUnitTest --tests
'*CardTest*'
It says: Run the card tests

  Allow once
  Deny";
    assert_eq!(r.boxed().join("\n"), want);
    assert_eq!(r.footer(), "↓ to choose · → open the session · esc");
    let buf = r.buffer();
    let (x, y) = find(&buf, "╭");
    assert_eq!(buf[(x, y)].fg, super::super::ui::AMBER);
    r.rest();
    r.key(KeyCode::Down);
    assert_eq!(r.picked().as_deref(), Some("Allow once"));
    assert_eq!(r.footer(), "enter to allow once · ↓ deny · → open · esc");
    r.size.0 = 100;
    let wide = "enter to allow once · ↓ deny · → open the session · esc";
    assert_eq!(r.footer(), wide);
    // Alone, and asked for before but not allowed; with a name that leaves no room for the count.
    let mut r = Rig::asks(&hook, (100, 40));
    let call = |r: &mut Rig, times| {
        r.app.ask = None;
        r.app.peek = true;
        r.app.set_snapshot(r.app.snap.clone());
        let (_, id) = r.app.ask_wanted(r.now).unwrap();
        let mut p = Rig::prompt(&id, &hook);
        p.asked_before = Some(AskedBefore {
            times,
            // A no may have come since, when it was asked for more than once.
            allowed_at: (times > 1).then_some(NOW - 240_000),
        });
        r.app.ask_read(&id, Ok(vec![p]), r.now);
    };
    call(&mut r, 2);
    assert_eq!(r.boxed()[1], "3rd time in 10 min");
    let mut s = snap();
    s.sessions[0].info.name = "A session with a name".into();
    r = Rig::of(s, (49, 40));
    call(&mut r, 1);
    assert_eq!(r.boxed()[1], "1 of 3 · 2nd time in 10 min");
    let mut s = snap();
    s.sessions.truncate(1);
    r = Rig::of(s, (49, 40));
    call(&mut r, 1);
    assert!(!r.has("1 of 1"));
}

/// There is no undo: Enter alone, a letter or a number never answers, also not in a prompt that has
/// only just come up.
#[test]
fn nothing_is_picked_at_the_start_and_nothing_but_a_choice_and_enter_answers() {
    let hook = bash("git push");
    let mut r = Rig::asks(&hook, (100, 40));
    assert_eq!(r.picked(), None);
    let keys = "yYaA123nd".chars().map(KeyCode::Char);
    let others = [KeyCode::Enter, KeyCode::Left, KeyCode::Home];
    for k in keys.chain(others).chain([KeyCode::Char(' ')]) {
        r.app.status = None;
        assert_eq!(r.key(k), Action::None, "{k:?}");
        if matches!(k, KeyCode::Char(c) if c != ' ') {
            let hint = "no letter answers: ↓ to Deny, then type why";
            assert_eq!(r.footer(), hint, "{k:?}");
        }
        assert_eq!(r.picked(), None, "{k:?}");
        assert!(r.app.peek && r.has("Allow once"), "{k:?}");
    }
    let mut r = Rig::asks(&hook, (100, 40));
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    r.key(KeyCode::Down);
    let a = r.sent(KeyCode::Enter);
    let want = Answer {
        session: "cards".into(),
        id: "p-cards".into(),
        digest: prompt::digest(&hook).unwrap(),
        allow: true,
        words: None,
    };
    assert_eq!(a, want);
    // On its way: once is enough.
    assert!(r.has("Allow once  sent…") && !r.has("Deny"));
    for k in [KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
        assert_eq!(r.key(k), Action::None);
    }
    assert!(!r.has("not taken it yet"));
    r.now += Duration::from_secs(4);
    assert!(r.has("the session has not taken it yet"));

    // Keys typed for what was there before.
    let mut r = Rig::of(snap(), (100, 40));
    r.key(KeyCode::Char(' '));
    r.answers_with(&hook);
    for k in [KeyCode::Down, KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
        assert_eq!(r.press(k), Action::None, "it was never drawn");
    }
    r.screen();
    for k in [KeyCode::Down, KeyCode::Enter] {
        assert_eq!(r.key(k), Action::None, "just drawn");
    }
    r.rest();
    assert!(matches!(r.key(KeyCode::Enter), Action::Prompt(..)));
}

#[test]
fn allow_can_be_picked_only_once_the_last_line_was_in_sight() {
    for size in [(49, 41), (100, 40), (60, 30)] {
        let mut r = Rig::asks(&bash(&script()), size);
        assert!(r.has("Allow once   after the last line"), "{}", r.screen());
        assert!(r.has("2 lines delete: 23, 31"));
        assert!(r.footer().starts_with("↓ to read on · ↑ deny · → open"));
        assert!(r.has(" 1 echo line-1 "), "{}", r.screen());
        // From the top, Deny is one key away; what is after it isn't Allow.
        r.key(KeyCode::Up);
        assert!(r.picked().unwrap().starts_with("Deny"));
        r.key(KeyCode::Down);
        assert!(r.picked().unwrap().starts_with("Deny"));
        r.key(KeyCode::Up);
        assert_eq!(r.picked(), None);
        // Many keys and no frame: nobody saw those lines.
        for _ in 0..100 {
            r.press(KeyCode::Down);
        }
        r.press(KeyCode::Up);
        assert_eq!(r.press(KeyCode::Enter), Action::None);
        for _ in 0..100 {
            r.press(KeyCode::PageUp);
            r.press(KeyCode::Up);
        }
        assert!(r.has("Allow once   after the last line"), "{}", r.screen());

        let mut r = Rig::asks(&bash(&script()), size);
        let mut seen = 0;
        while r.picked().is_none() {
            let last = r.has("40 echo line-40");
            assert_eq!(r.has("after the last line"), !last, "{}", r.screen());
            r.key(KeyCode::Down);
            seen += 1;
            assert!(seen < 60, "{}", r.screen());
        }
        // The line after the end is Allow, and it says what it holds.
        let allow = "Allow once, with the 2 deletes";
        assert_eq!(r.picked().as_deref(), Some(allow));
        assert!(r.has("-40 of 40") && !r.has("space"));
        assert!(r
            .footer()
            .starts_with("enter to allow once, with the 2 deletes"));
        // Back at the top it still was read.
        r.key(KeyCode::Up);
        (0..60).for_each(|_| drop(r.key(KeyCode::PageUp)));
        assert!(r.has(" 1 echo line-1 ") && r.has(allow));
    }
    // Two clicks or keys in one frame are one answer.
    let mut r = Rig::asks(&bash("ls"), (100, 34));
    assert!(matches!(
        r.app.ask_choose(Choice::Allow, r.now),
        Action::Prompt(..)
    ));
    for c in [Choice::Allow, Choice::Deny] {
        assert_eq!(r.app.ask_choose(c, r.now), Action::None);
    }
    // By the page, too.
    let mut r = Rig::asks(&bash(&script()), (100, 34));
    for n in 0.. {
        if r.has("-40 of 40") {
            break;
        }
        assert!(r.has("after the last line") && n < 20);
        r.key(KeyCode::Char(' '));
    }
    r.key(KeyCode::Down);
    assert!(r.sent(KeyCode::Enter).allow);
}

/// However fast the wheel turns, the call goes by on the screen, all of it.
#[test]
fn many_turns_of_the_wheel_in_one_frame_skip_nothing() {
    use crossterm::event::MouseEventKind;
    let long: Vec<String> = (1..=300).map(|n| format!("echo line-{n}.")).collect();
    let mut r = Rig::asks(&bash(&long.join("\n")), (49, 40));
    let mut seen = String::new();
    for _ in 0..30 {
        seen += &r.screen();
        assert_eq!(r.has("after the last line"), !seen.contains("line-300."));
        for _ in 0..500 {
            r.app
                .handle_mouse(MouseEventKind::ScrollDown, Pointer::Nothing, r.now);
        }
    }
    for n in 1..=300 {
        assert!(seen.contains(&format!("line-{n}.")), "line {n}");
    }
    assert!(!r.has("after the last line"));
}

/// Another size of the window may put what the session says into the part that scrolls.
#[test]
fn what_was_read_stays_read_in_a_window_of_another_size() {
    let mut hook = bash(&script());
    hook["tool_input"]["description"] = json!(format!("{}the-end", "word ".repeat(12)));
    let mut r = Rig::asks(&hook, (49, 40));
    assert!(r.has("the-end"));
    while r.has("after the last line") {
        r.key(KeyCode::Down);
    }
    for h in 20..60 {
        r.size.1 = h;
        r.screen();
        for _ in 0..80 {
            r.key(KeyCode::PageDown);
        }
        let small = r.has("Make the window larger");
        assert!(
            small || (!r.has("after the last line") && r.has("the-end")),
            "{h}\n{}",
            r.screen()
        );
    }
}

/// A window that shows less of it shows no Allow, and one that is made larger asks for it to be read.
#[test]
fn a_window_that_is_too_small_answers_nothing() {
    for h in (3..60).step_by(3) {
        for w in [38, 49] {
            let mut r = Rig::asks(&bash(&script()), (w, h));
            for _ in 0..40 {
                r.key(KeyCode::PageDown);
            }
            r.key(KeyCode::Down);
            // What was sent was on the screen to its end, and so was the choice.
            let screen = r.screen();
            if let Action::Prompt(a, _) = r.key(KeyCode::Enter) {
                assert!(a.allow, "{w}x{h}");
                assert!(screen.contains("❯ Allow once"), "{w}x{h}\n{screen}");
                assert!(screen.contains("line-40"), "{w}x{h}\n{screen}");
            } else {
                assert!(h < 30, "{w}x{h}\n{screen}");
            }
        }
    }
}

#[test]
fn a_call_that_cant_be_shown_whole_has_no_allow() {
    let long = format!("python3 - <<'EOF'\n{}", "x = 1\n".repeat(8000));
    for (command, why) in [
        (long.as_str(), "Too long to show or check whole"),
        ("rm a\u{200b}b", "It has characters that don't show"),
        ("API_KEY=FAKE123456 x", "is hidden"),
    ] {
        let mut r = Rig::asks(&bash(command), (49, 40));
        assert!(r.has(why), "{}", r.screen());
        assert!(!r.has("Allow"), "{}", r.screen());
        r.key(KeyCode::Up);
        assert!(r.picked().unwrap().starts_with("Deny"));
        assert_eq!(r.app.ask_choose(Choice::Allow, r.now), Action::None);
        assert!(!r.sent(KeyCode::Enter).allow);
    }
    // The first lines, and nothing to scroll through: no Allow comes of it.
    let mut r = Rig::asks(&bash(&long), (49, 60));
    let want = r.boxed().join("\n");
    assert!(want.contains(" 8 x = 1\nlines 1-8 of "), "{want}");
    assert!(want.contains("+\n\nToo long to show or check whole here, so it\n"));
    assert!(want.contains("can't be allowed from here.\n→ to open the session\n\n  Deny"));
    assert_eq!(r.footer(), "↓ deny · → open the session · esc");
    r.key(KeyCode::PageDown);
    r.key(KeyCode::Char(' '));
    assert_eq!(r.boxed().join("\n"), want);
    r.key(KeyCode::Down);
    assert!(r.picked().unwrap().starts_with("Deny"));
    let mut r = Rig::asks(&bash(&long), (49, 60));
    r.key(KeyCode::Down);
    assert!(r.picked().unwrap().starts_with("Deny"), "the first ↓");
    let r = Rig::asks(&bash("rm a\u{200b}b"), (49, 40));
    assert!(r.has("rm a<U+200B>b") && !r.has("look like"));
    let buf = r.buffer();
    let (x, y) = find(&buf, "<U+200B>");
    assert_eq!(buf[(x, y)].bg, super::super::ui::AMBER);
}

#[test]
fn the_start_of_a_call_doesnt_look_like_all_of_it() {
    // Something in it is hidden, and it is long.
    let lines = |n: usize| match n {
        3 => "export API_KEY=FAKE123456".to_owned(),
        50 => "rm -rf dist".to_owned(),
        n => format!("echo {n}"),
    };
    let script = (1..=60).map(lines).collect::<Vec<_>>().join("\n");
    let mut hook = call(
        "Bash",
        json!({"command": script, "timeout": 5, "description": "Clean up", "run_in_background": true}),
    );
    hook["cwd"] = json!("/home/me/shop/app");
    hook["agent_id"] = json!("a1");
    hook["agent_type"] = json!("general-purpose");
    for size in [(100, 60), (49, 60), (49, 24)] {
        let r = Rig::asks(&hook, size);
        assert!(r.has(" of 60"), "{}", r.screen());
        assert!(r.has("1 line deletes: 50") && !r.has("At least"));
        assert!(r.has("subagent") && r.has("general-purpose") && r.has("in ~/shop/app"));
        assert!(r.has("also in it: timeout, run_in_background"));
        assert!(r.has("It says: Clean up") && r.has("is hidden"));
        assert!(!r.has("Allow once"));
    }
    assert!(Rig::asks(&hook, (100, 60)).has("lines 1-8 of 60"));

    // Cut: how much more there is isn't known.
    let long = format!("rm -rf dist\n{}", "x = 1\n".repeat(8000));
    let input = json!({"command": long, "timeout": 5, "description": "Clean up"});
    let r = Rig::asks(&call("Bash", input), (49, 40));
    assert!(r.has("At least 1 line deletes: 1"), "{}", r.screen());
    let row = r
        .boxed()
        .into_iter()
        .find(|l| l.starts_with("lines 1-8 of "));
    assert!(row.unwrap().ends_with('+'));
    // Also with something hidden before that, and with no line that deletes in what is there.
    let input = json!({"a": "API_KEY=FAKE123456", "command": "ls\n".repeat(20_000)});
    let r = Rig::asks(&call("Bash", input), (100, 40));
    assert!(r.has("Too long to show or check whole here") && r.has("+"));
    let r = Rig::asks(&bash(&"x".repeat(40_000)), (49, 40));
    assert!(r.has("only the start of it"), "{}", r.screen());

    // The number is the one beside the last line, of a field that isn't the first, too.
    let file = json!({"file_path": "/home/me/shop/a.txt", "content": "x\n".repeat(99), "z": 1});
    let mut hook = call("Write", file);
    hook["tool_input"]["z"] = json!("API_KEY=FAKE123456");
    let r = Rig::asks(&hook, (49, 40));
    assert!(r.has(" 5 x") && !r.has(" 6 x"), "{}", r.screen());
    assert!(r.has("lines 1-5 of 100") && r.has("also in it: z"));

    // More names than there is room for.
    let mut input = json!({"command": script});
    for n in 10..40 {
        input[format!("field_{n}")] = json!(n);
    }
    let r = Rig::asks(&call("Bash", input), (49, 40));
    let row = r
        .boxed()
        .into_iter()
        .find(|l| l.starts_with("also in it: "));
    assert_eq!(row.unwrap(), "also in it: field_10, field_11 and 28 more");
}

#[test]
fn a_session_that_leaves_its_usual_folder_says_where_it_is() {
    const SHOP: &str = "/home/me/shop";
    const OWN: &str = "/home/me/shop/.claude/worktrees/cards";
    // What is said when the session was started in `start`, was seen in those folders one after the
    // other, and asks in the last.
    let says = |start: &str, seen: &[&str], branch: Option<&str>| {
        let at = |cwd: &str| {
            let mut s = snap();
            s.sessions[0].info.project_dir = start.into();
            s.sessions[0].info.cwd = cwd.into();
            s.sessions[0].info.worktree_branch = branch.map(str::to_owned);
            s
        };
        let mut r = Rig::of(at(seen[0]), (100, 40));
        for cwd in &seen[1..] {
            r.app.set_snapshot(at(cwd));
        }
        r.key(KeyCode::Char(' '));
        let mut hook = bash("make clean");
        hook["cwd"] = json!(seen.last().unwrap());
        r.answers_with(&hook);
        let row = r.boxed().into_iter().find(|l| l.starts_with("in "));
        row.unwrap_or_default()
    };
    // Its only one, or the worktree it went into.
    assert_eq!(says(SHOP, &[SHOP], None), "");
    assert_eq!(says(OWN, &[OWN], None), "");
    assert_eq!(says(SHOP, &[OWN], Some("cards")), "");
    assert_eq!(says(SHOP, &[SHOP, OWN], None), "");
    // From its worktree to the main checkout: seen here, or told by how it was started or its branch.
    assert_eq!(says(SHOP, &[SHOP, OWN, SHOP], None), "in ~/shop");
    assert_eq!(says(OWN, &[SHOP], None), "in ~/shop");
    assert_eq!(says(SHOP, &[SHOP], Some("cards")), "in ~/shop");
    // To another's worktree, one kept elsewhere, and a folder within its own.
    let other = "/home/me/shop/.claude/worktrees/search";
    let said = "in ~/shop/.claude/worktrees/search";
    assert_eq!(says(OWN, &[other], None), said);
    assert_eq!(says(SHOP, &[OWN, other], Some("cards")), said);
    assert_eq!(says(SHOP, &["/home/me/wt"], Some("cards")), "in ~/wt");
    let sub = format!("{SHOP}/app");
    assert_eq!(says(SHOP, &[&sub], None), "in ~/shop/app");
    assert_eq!(says(SHOP, &[&sub, SHOP], None), "");
}

/// What is usual is a guess, so what deletes always says where.
#[test]
fn what_deletes_always_says_its_folder() {
    let said = |command: &str| {
        let r = Rig::asks(&bash(command), (100, 40));
        r.boxed()[1].clone()
    };
    assert_eq!(said("make clean"), "");
    assert_eq!(said("rm -rf dist"), "in ~/shop · this deletes");
    assert_eq!(said("cd x\nrm -rf dist"), "in ~/shop · 1 line deletes: 2");
}

#[test]
fn only_its_own_home_is_shortened() {
    let mut hook = bash("rm -rf build");
    for (cwd, shown) in [
        ("/home/me/other", "in ~/other"),
        ("/Users/me/shop", "in ~/shop"),
        ("/home/me", "in ~ "),
        ("/home/you/shop", "in /home/you/shop"),
        ("/home/me.old/shop", "in /home/me.old/shop"),
        ("/Users/Shared/shop", "in /Users/Shared/shop"),
        ("/srv/home/me/shop", "in /srv/home/me/shop"),
    ] {
        hook["cwd"] = json!(cwd);
        let r = Rig::asks(&hook, (100, 40));
        assert!(r.has(shown), "{cwd}: {}", r.screen());
    }
    // Whose home it is isn't known.
    let mut s = snap();
    s.machines[0].user = String::new();
    let mut r = Rig::of(s, (100, 40));
    r.key(KeyCode::Char(' '));
    r.answers_with(&{
        hook["cwd"] = json!("/home/me/other");
        hook
    });
    assert!(r.has("in /home/me/other"), "{}", r.screen());
}

/// An agent of 1.78.0 gives `hidden` as the reason for a call that is cut, too.
#[test]
fn a_call_that_was_cut_is_known_by_its_size_too() {
    let old = |hook: &Value| {
        let mut r = Rig::of(snap(), (49, 40));
        r.key(KeyCode::Char(' '));
        r.answers(|id| {
            let mut p = Rig::prompt(id, hook);
            assert!(!p.allowable);
            p.gap = Some(PromptGap::Hidden);
            p
        });
        r.rest();
        r
    };
    let start = "export API_KEY=FAKE123456\nrm -rf dist\n";
    let r = old(&bash(&format!("{start}{}", "x = 1\n".repeat(8000))));
    let rows = r.boxed().join("\n");
    let of = rows.split("lines 1-8 of ").nth(1).expect(&rows);
    assert!(of.split('\n').next().unwrap().ends_with('+'), "{rows}");
    assert!(rows.contains("At least 1 line deletes: 2"), "{rows}");
    let rows = rows.replace('\n', " ");
    assert!(rows.contains("Too long to show or check whole here, and something like a password"));
    // All of it came, though it is almost as large.
    let r = old(&bash(&format!("{start}{}", "x = 1\n".repeat(5400))));
    assert!(r.has("lines 1-8 of 5403") && !r.has("5403+") && !r.has("Too long"));
    // Cut in the middle of a character, and in a field after the first.
    let input = json!({"a": "API_KEY=FAKE123456", "command": "😀".repeat(9000)});
    assert!(old(&call("Bash", input)).has("Too long to show or check whole"));
    // By its many fields.
    let mut input = json!({"a": "API_KEY=FAKE123456"});
    for n in 0..80 {
        input[format!("field_{n}")] = json!(n);
    }
    let r = old(&call("mcp__shop__set", input));
    assert!(r.has("Too long to show or check whole"), "{}", r.screen());
    // One that is all there.
    let r = old(&bash(&format!("{start}{}", "x = 1\n".repeat(58))));
    assert!(r.has("lines 1-8 of 61") && !r.has("61+") && r.has("1 line deletes: 2"));
    assert!(!r.has("At least") && !r.has("Too long"));
}

#[test]
fn a_call_with_no_input_can_be_allowed() {
    let hook = call("mcp__shop__list", json!({}));
    let mut r = beside(&hook, (49, 40));
    r.rest();
    assert_eq!(
        r.boxed()[1..].join("\n"),
        "\nNo input\n\n  Allow once\n  Deny"
    );
    assert!(r.has("wants to use mcp__shop__list"));
    r.key(KeyCode::Tab);
    assert_eq!(r.picked().as_deref(), Some("Allow once"));
    assert!(r.sent(KeyCode::Enter).allow);
    // An input that is no object isn't a call that a view is asked about.
    assert!(prompt::shown(&call("mcp__shop__list", json!([])), "p", NOW).is_none());
}

#[test]
fn letters_that_may_only_look_like_others_are_marked() {
    let mut hook = bash("curl p\u{430}ypal.com");
    let r = Rig::asks(&hook, (100, 40));
    assert!(r.has("1 letter may only look like another."));
    let buf = r.buffer();
    let (x, y) = find(&buf, "\u{430}");
    assert_eq!(buf[(x, y)].bg, super::super::ui::AMBER);
    assert_ne!(buf[(x - 1, y)].bg, super::super::ui::AMBER);

    // In a line further on, and at the very start of a row.
    let two = format!("ls\necho {}\u{435}x", "y".repeat(60));
    let r = Rig::asks(&bash(&two), (49, 40));
    let buf = r.buffer();
    let marks = buf
        .content
        .iter()
        .filter(|c| c.bg == super::super::ui::AMBER);
    let marks: Vec<_> = marks.map(|c| c.symbol()).collect();
    assert_eq!(marks, ["\u{435}"]);

    let r = Rig::asks(&bash(&"é1 ".repeat(201)), (100, 60));
    assert!(r.has("200 letters may only look like others, and more, not marked."));

    hook = call("mcp__sh\u{43e}p__refund", json!({"\u{430}mount": 5}));
    hook["cwd"] = json!("/home/me/sh\u{43e}p");
    let r = Rig::asks(&hook, (100, 40));
    let parts = "A letter in the tool's name and the folder and a field's name may only look like";
    assert!(r.has(parts), "{}", r.screen());
    assert!(r.has("Cards wants to use mcp__sh\u{43e}p__refund"));
    assert!(r.has("in ~/sh\u{43e}p") && r.has("\u{430}mount: 5"));
    let buf = r.buffer();
    for part in ["mcp__", "~/sh", "\u{430}mount"] {
        let (x, y) = find(&buf, part);
        assert_eq!(buf[(x, y)].bg, super::super::ui::AMBER, "{part}");
    }
    // Spelled out it looks like no other, unless one beside it does.
    for (folder, says) in [("sho\u{301}p", false), ("sh\u{43e}\u{301}p", true)] {
        hook = call("mcp__shop__refund", json!({"amo\u{301}unt": 5}));
        hook["cwd"] = json!(format!("/home/me/{folder}"));
        let r = Rig::asks(&hook, (100, 40));
        assert!(r.has("<U+0301>p"), "{}", r.screen());
        assert!(r.has("amo<U+0301>unt: 5"));
        assert_eq!(r.has("A letter in the folder may only look like"), says);
        assert_eq!(r.has("look like"), says);
    }
    let far = format!("ls{}; rm x", " ".repeat(300));
    let r = Rig::asks(&bash(&far), (100, 40));
    assert!(r.has("It has a long blank stretch: more comes after."));
}

/// Every field of the call, what the session says included: an Allow is for all of it.
#[test]
fn all_of_a_call_is_there() {
    let hook = call(
        "Bash",
        json!({"command": "ls", "timeout": 5, "n": "5", "run_in_background": true,
            "list": ["a\nb"], "blank": "", "note": "one\ntwo", "description": "Look"}),
    );
    let mut r = Rig::asks(&hook, (100, 50));
    let want = "\
ls
timeout: 5
n: \"5\"
run_in_background: true
list: [\"a\\nb\"]
blank: (empty)

note:
 1 one
 2 two
It says: Look";
    assert!(r.boxed().join("\n").contains(want), "{}", r.screen());

    // Only a shell's: elsewhere it may do something.
    let issue = call(
        "mcp__x__run",
        json!({"command": "ls", "description": "Look"}),
    );
    let shown = Rig::asks(&issue, (100, 40));
    assert!(shown.has("description: Look") && !shown.has("It says"));

    // Too long to be under the call, it is read with it.
    let mut long = bash("ls");
    long["tool_input"]["description"] = json!(format!("{}the-end", "word ".repeat(200)));
    r = Rig::asks(&long, (49, 36));
    assert!(r.has("after the last line") && !r.has("the-end"));
    while !r.has("the-end") {
        r.key(KeyCode::Down);
    }
    assert!(r.has("the-end") && !r.has("after the last line"));

    let mut sub = call(
        "Edit",
        json!({"file_path": "/w/a.rs", "old_string": "a", "new_string": "b"}),
    );
    sub["agent_id"] = json!("a1");
    sub["agent_type"] = json!("general-purpose");
    let r = Rig::asks(&sub, (100, 40));
    assert!(r.has("Cards wants to change a file"));
    assert!(r.has("asked by its subagent general-purpose"));
    let whole = "/w/a.rs\nold_string: a\nnew_string: b";
    assert!(r.boxed().join("\n").contains(whole));
}

#[test]
fn ctrl_c_clears_the_words_of_a_deny_and_decides_nothing() {
    let mut r = Rig::asks(&bash("git push"), (49, 40));
    r.key(KeyCode::Up);
    r.types("not on main", None);
    assert!(r.has("❯ Deny  not on main"));
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(r.app.handle_key(ctrl_c, r.now), Action::None);
    r.screen();
    assert!(r.has("❯ Deny  a few words for it, or none"));
}

#[test]
fn a_deny_takes_words_and_no_allow_goes_with_them() {
    let mut r = Rig::asks(&bash("git push"), (49, 40));
    r.key(KeyCode::Up);
    assert!(r.has("❯ Deny  a few words for it, or none"));
    assert!(r.footer().starts_with("enter to deny · or type why ·"));
    for c in "not 1 on main".chars() {
        assert_eq!(r.key(KeyCode::Char(c)), Action::None);
    }
    assert!(r.has("❯ Deny  not 1 on main"));
    assert_eq!(r.footer(), "enter to deny with these words · esc");
    assert!(r.has("Allow once   not with words for a Deny"));
    // Up from there is no Allow.
    r.key(KeyCode::Up);
    assert_eq!(r.picked(), None);
    assert_eq!(r.app.ask_choose(Choice::Allow, r.now), Action::None);
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    r.key(KeyCode::Down);
    assert!(r.has("❯ Deny  not 1 on main"));
    r.app.paste(", use a\nbranch\u{1b}", r.now);
    // A new line as elsewhere: shift+enter, ctrl+j, and enter after a backslash.
    for (code, with) in [
        (KeyCode::Enter, KeyModifiers::SHIFT),
        (KeyCode::Char('j'), KeyModifiers::CONTROL),
    ] {
        assert_eq!(
            r.app.handle_key(KeyEvent::new(code, with), r.now),
            Action::None
        );
        r.key(KeyCode::Char('x'));
    }
    r.key(KeyCode::Char('\\'));
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert!(
        r.has("❯ Deny  branch         x         x"),
        "{}",
        r.screen()
    );
    assert!(r.has("rows 2-5 of 5"));
    let a = r.sent(KeyCode::Enter);
    assert_eq!(
        a.words.as_deref(),
        Some("not 1 on main, use a\nbranch\nx\nx")
    );
    assert!(!a.allow && r.app.reply.is_empty());

    // Pasted text goes nowhere else, and never answers.
    let mut r = Rig::asks(&bash("git push"), (49, 40));
    r.app.paste("yes\n", r.now);
    r.app.add_image("/x.png".into(), r.now);
    assert!(r.app.reply.is_empty() && r.app.input.is_empty() && r.picked().is_none());
    r.key(KeyCode::Up);
    assert_eq!(r.sent(KeyCode::Enter).words, None);
    // No more than the server takes.
    let mut r = Rig::asks(&bash("git push"), (100, 60));
    r.key(KeyCode::Up);
    r.app.paste(&"x".repeat(3000), r.now);
    r.press(KeyCode::Char('y'));
    r.size.1 = 90;
    r.screen();
    assert_eq!(r.sent(KeyCode::Enter).words.unwrap().len(), 2000);
}

/// Every character of a call is on the screen as itself or spelled out, whatever is beside it.
#[test]
fn no_character_of_a_call_is_left_out() {
    let of: Vec<char> = "ab/-. \n\t\u{301}\u{338}\u{20dd}\u{1100}\u{1161}\u{11a8}\u{200b}\u{200d}\u{202e}\
        \u{fe0f}\u{a0}\u{903}\u{94d}\u{93f}\u{915}\u{ff9e}\u{e33}\u{e01}\u{d4e}\u{1f1e7}\u{5d0}\u{5b0}\u{644}\u{627}好한ü\
        🙂👍\u{1f3fd}\u{1f1ec}\u{1f1e7}\u{2764}\u{ad}\u{7}\u{1b}\u{85}\u{2028}\u{e000}"
        .chars()
        .collect();
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for round in 0..600 {
        let text: String = (0..1 + next(60)).map(|_| of[next(of.len())]).collect();
        let text = format!("x{text}y");
        let r = Rig::asks(&bash(&text), (if round % 2 == 0 { 49 } else { 100 }, 90));
        let gutter = if text.contains('\n') { 3 } else { 0 };
        let buf = r.buffer();
        let mut screen = String::new();
        for y in 0..r.size.1 {
            let row = (2 + gutter..r.size.0 - 1).map(|x| buf[(x, y)].symbol());
            row.for_each(|s| screen.extend(s.chars().filter(|c| *c != ' ')));
        }
        let shows = |mut rest: &str| {
            text.chars().filter(|c| !" \n\t".contains(*c)).all(|c| {
                let spelled = format!("<U+{:04X}>", c as u32);
                let after = rest.strip_prefix(&spelled).or_else(|| rest.strip_prefix(c));
                rest = after.unwrap_or(rest);
                after.is_some()
            })
        };
        let there = screen.char_indices().any(|(at, _)| shows(&screen[at..]));
        assert!(
            there,
            "{text:?}\n{screen}\n{}",
            r.screen().replace("  ", "")
        );
    }
    for (command, want) in [
        ("rm -rf build\u{338}/x", "rm -rf build<U+0338>/x"),
        ("rm a\u{301}b", "rm a<U+0301>b"),
        ("ls \u{1161} x", "ls <U+1161> x"),
        ("ls \u{903} x", "ls <U+0903> x"),
        ("echo कि", "echo क<U+093F>"),
    ] {
        let r = Rig::asks(&bash(command), (49, 40));
        assert!(r.has(want) && r.has("Allow once"), "{}", r.screen());
        assert!(!r.has("look like"), "{}", r.screen());
        assert_eq!(
            r.has("Spelled out: 1 character that"),
            !command.contains('क')
        );
    }
    // In a name that is a part of the view's own line, a line end and a blank at its edge too.
    let mut hook = call("T\n", json!({"a\tb ": 1}));
    hook["cwd"] = json!("/home/me/shop\n/evil ");
    let r = Rig::asks(&hook, (100, 40));
    for part in [
        "use T<U+000A>",
        "in ~/shop<U+000A>/evil<U+0020>",
        "a<U+0009>b<U+0020>: 1",
    ] {
        assert!(r.has(part), "{part}\n{}", r.screen());
    }
    assert!(!r.has("Allow"));
}

#[test]
fn blanks_at_an_edge_are_marked() {
    let amber = |hook: &Value, w: u16| {
        let r = Rig::asks(hook, (w, 40));
        let buf = r.buffer();
        let blank =
            |c: &&ratatui::buffer::Cell| c.bg == super::super::ui::AMBER && c.symbol() == " ";
        buf.content.iter().filter(blank).count()
    };
    let write = |path: &str| call("Write", json!({"file_path": path, "content": "x"}));
    assert_eq!(amber(&write("/x/a b"), 49), 0);
    assert_eq!(amber(&write("/x/a \t"), 49), 5);
    assert_eq!(amber(&write("  /x/a"), 49), 2);
    assert_eq!(amber(&bash("rm a\\ \n  b"), 49), 1);
    // Where the row is full, they are on the next.
    let full = format!("{}   ", "x".repeat(45));
    assert_eq!(amber(&bash(&full), 49), 3);
}

/// An answer that nobody knows the fate of may be the one that counted.
#[test]
fn after_an_answer_that_is_unsure_nothing_says_that_none_counted() {
    let again = |then: Outcome| {
        let mut r = Rig::asks(&bash("git push"), (100, 40));
        r.key(KeyCode::Down);
        let a = r.sent(KeyCode::Enter);
        r.app.ask_answered(&a, "Cards", Outcome::Unsure, r.now);
        assert!(r.has("– Cards: sent, not confirmed, look there"));
        r.answers_with(&bash("git push"));
        r.rest();
        r.key(KeyCode::Down);
        let a = r.sent(KeyCode::Enter);
        r.app.ask_answered(&a, "Cards", then, r.now);
        r
    };
    let r = again(Outcome::Late);
    assert!(r.has("– Cards: answered already, maybe by you"));
    let r = again(Outcome::Gone);
    assert!(r.has("– Cards: waits no more, maybe by you"));
    let r = again(Outcome::Offline);
    assert!(r.has("– Cards: not sent") || r.has("✗ Cards: not sent, mini-2 is away"));
    for sent in [1, 2] {
        let mut r = Rig::asks(&bash("git push"), (100, 40));
        for _ in 0..sent {
            r.key(KeyCode::Down);
            let a = r.sent(KeyCode::Enter);
            r.app.ask_answered(&a, "Cards", Outcome::Unsure, r.now);
            r.answers_with(&bash("git push"));
            r.rest();
        }
        // Closed and open again, too.
        r.key(KeyCode::Esc);
        r.app.ask = None;
        r.key(KeyCode::Char(' '));
        r.app.ask_wanted(r.now).unwrap();
        r.app.ask_read("p-cards", Err("no".into()), r.now);
        assert!(r.has("Trying again") && !r.has("Nothing was sent"));
        r.gone("cards", |_| {});
        assert!(
            r.has("It was answered already, maybe by you.") || r.has("You may have answered it.")
        );
    }
    // With the box closed and open again while it was on its way.
    let mut r = Rig::asks(&bash("git push"), (100, 40));
    r.key(KeyCode::Down);
    let a = r.sent(KeyCode::Enter);
    r.key(KeyCode::Esc);
    r.key(KeyCode::Char(' '));
    r.app.ask_answered(&a, "Cards", Outcome::Unsure, r.now);
    r.answers_with(&bash("git push"));
    r.gone("cards", |_| {});
    assert!(r.has("It was answered already, maybe by you."));
    // One that is known not to have been used counts for nothing.
    let mut r = Rig::asks(&bash("git push"), (100, 40));
    r.key(KeyCode::Down);
    assert_eq!(r.sent(KeyCode::Enter).id, a.id);
    r.app.ask_answered(&a, "Cards", Outcome::Offline, r.now);
    r.answers_with(&bash("git push"));
    r.gone("cards", |_| {});
    assert_eq!(r.boxed().last().unwrap(), "It was answered already.");
}

/// The cursor's row can be another session than the one in the box.
#[test]
fn no_key_in_the_box_is_for_the_row_the_cursor_is_on() {
    let mut r = Rig::asks(&bash("git push"), (100, 40));
    r.app.selected = Some(RowId::Session("search".into()));
    for c in ['x', 't', 'g', 'o', 'r', 'n', 's'] {
        for pick in [None, Some(KeyCode::Up)] {
            pick.map(|k| r.key(k));
            for _ in 0..2 {
                let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
                assert_eq!(r.app.handle_key(key, r.now), Action::None, "{c}");
            }
        }
    }
    assert!(r.has("Cards wants to run a command"));
}

/// What isn't on the screen can't be answered, though it was read.
#[test]
fn a_window_made_too_small_takes_the_pick_away() {
    for small in [(49, 9), (100, 6), (37, 40), (3, 40)] {
        for key in [KeyCode::Down, KeyCode::Up] {
            let mut r = Rig::asks(&bash("git push"), (49, 40));
            r.key(key);
            assert!(r.picked().is_some());
            let was = std::mem::replace(&mut r.size, small);
            r.screen();
            assert_eq!(
                r.app.ask_choose(Choice::Allow, r.now),
                Action::None,
                "{small:?}{}",
                r.screen()
            );
            assert_eq!(r.press(KeyCode::Enter), Action::None, "{small:?}");
            r.size = was;
            r.rest();
            assert_eq!(r.picked(), None, "{small:?}");
            assert_eq!(r.press(KeyCode::Enter), Action::None, "{small:?}");
        }
    }
    // Drawn, but not all of it on the screen: it wasn't seen.
    let mut r = Rig::of(snap(), (49, 40));
    r.key(KeyCode::Char(' '));
    let (_, id) = r.app.ask_wanted(r.now).unwrap();
    let p = Rig::prompt(&id, &bash("git push"));
    r.app.ask_read(&id, Ok(vec![p]), r.now);
    let d = r
        .app
        .ask
        .as_ref()
        .unwrap()
        .draw(true, 45, 30, r.now, NOW)
        .unwrap();
    let later = r.now + Duration::from_secs(5);
    let ask = |r: &Rig, rows: usize| r.app.ask.as_ref().unwrap().drew(&d, rows, r.now);
    ask(&r, d.lines.len() - 1);
    assert_eq!(r.app.ask_choose(Choice::Allow, later), Action::None);
    ask(&r, d.lines.len());
    assert!(matches!(
        r.app.ask_choose(Choice::Allow, later),
        Action::Prompt(..)
    ));
}

/// A part of the call counts as read only when all before it was.
#[test]
fn the_end_of_a_call_alone_is_not_all_of_it() {
    let long = bash(&[script(), script(), script()].join("\n"));
    let mut there = Rig::asks(&long, (49, 40));
    while there.has("after the last line") {
        there.key(KeyCode::Down);
    }
    let end = there
        .app
        .ask
        .as_ref()
        .unwrap()
        .draw(true, 45, 30, there.now, NOW)
        .unwrap();
    assert!(end.lines.iter().any(|l| l.to_string().contains("line-40")));
    let mut r = Rig::asks(&long, (49, 40));
    r.app.ask.as_ref().unwrap().drew(&end, 99, r.now);
    assert_eq!(r.app.ask_choose(Choice::Allow, r.now), Action::None);
}

/// The box stays, without its choices, and the next prompt comes only after Enter.
#[test]
fn a_prompt_answered_meanwhile_loses_its_choices() {
    let mut r = Rig::asks(&bash("git push"), (49, 40));
    r.key(KeyCode::Down);
    r.gone("cards", |_| {});
    let want = "\
It was answered already.";
    assert_eq!(r.boxed().join("\n"), want);
    assert_eq!(r.footer(), "enter for the next · esc to close");
    for c in [Choice::Allow, Choice::Deny] {
        assert_eq!(r.app.ask_choose(c, r.now), Action::None);
    }
    assert_eq!(r.key(KeyCode::Down), Action::None);
    // Enter, meant for Allow, sends nothing: it shows the next, with nothing picked.
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    r.answers_with(&bash("ls"));
    assert!(r.has("Checkout wants to run a command") && r.boxed()[0].ends_with("1 of 2"));
    assert_eq!(r.picked(), None);
    assert_eq!(r.app.selected, Some(RowId::Session("checkout".into())));
    assert_eq!(r.key(KeyCode::Enter), Action::None);

    // Never more than the list tells.
    type Then = fn(&mut SessionInfo);
    let still: Then = |s| {
        s.status = Some(SessionStatus::Waiting);
        s.waiting_for = Some("permission prompt".into());
    };
    let done: Then = |s| {
        s.status = Some(SessionStatus::Idle);
        s.state = SessionState::Done;
    };
    for (then, why) in [
        (still, "It can only be answered in the session now."),
        (done, "It no longer waits here."),
    ] {
        let mut r = Rig::asks(&bash("git push"), (100, 40));
        r.gone("cards", then);
        assert!(r.has(why) && !r.has("answered already"), "{why}");
    }
    let mut r = Rig::asks(&bash("git push"), (100, 40));
    r.app.set_snapshot(Snapshot::default());
    assert!(r.has("The session is gone from the list.") && r.footer() == "esc to close");
    assert_eq!(r.footer(), "esc to close");
    // A subagent's: the session shows it itself then, which the list says later.
    let mut hook = bash("git push");
    hook["agent_id"] = json!("a1");
    let mut r = Rig::asks(&hook, (100, 40));
    r.gone("cards", |_| {});
    assert!(r.has("It no longer waits here."));
    // The session is gone from the server's answer, before the list says so.
    let mut r = Rig::of(snap(), (100, 40));
    r.key(KeyCode::Char(' '));
    r.app.ask_wanted(r.now).unwrap();
    r.app.ask_read("p-cards", Ok(vec![]), r.now);
    assert!(r.has("It no longer waits here.") && !r.has("Allow"));
}

#[test]
fn what_came_of_an_answer_is_said_over_the_next_prompt() {
    let answer = |r: &mut Rig, deny: bool, words: &str| {
        r.key(if deny { KeyCode::Up } else { KeyCode::Down });
        if deny {
            r.app.paste(words, r.now);
            r.screen();
        }
        r.sent(KeyCode::Enter)
    };
    for (deny, words, said) in [
        (false, "", "✓ Cards allowed, it runs"),
        (true, "", "✓ Cards denied"),
        (true, "no", "✓ Cards denied, with your words"),
    ] {
        let mut r = Rig::asks(&bash("git push"), (100, 40));
        let a = answer(&mut r, deny, words);
        // The list has it off before the answer is here: the box waits for that.
        r.gone("cards", |_| {});
        assert!(r.has("sent…"));
        r.app.ask_answered(&a, "Cards", Outcome::Taken, r.now);
        // Keys typed ahead answer nothing that nobody saw.
        for k in [KeyCode::Enter, KeyCode::Down, KeyCode::Enter] {
            assert_eq!(r.press(k), Action::None);
        }
        r.answers_with(&bash(&script()));
        for k in [KeyCode::Up, KeyCode::Enter, KeyCode::Up] {
            assert_eq!(r.press(k), Action::None);
        }
        let rows = r.boxed();
        assert_eq!(rows[0], said);
        assert!(rows[1].starts_with("Checkout wants to run a command  "));
        assert!(rows[1].ends_with(" 1 of 2"), "{}", rows[1]);
        assert_eq!(r.picked(), None);
    }
    let because = Outcome::NotSent("the fleet server can't be reached.".into());
    for (outcome, said, over) in [
        (
            Outcome::Late,
            "– Cards: answered already, yours not used",
            true,
        ),
        (
            Outcome::Gone,
            "– Cards: waits no more, yours not used",
            true,
        ),
        (Outcome::NoHook, "✗ Cards: not taken, answer it there", true),
        (Outcome::Offline, "✗ Cards: not sent, mini-2 is away", false),
        (
            Outcome::Unsupported,
            "– Cards: answer it there, not from mini-2",
            false,
        ),
        (Outcome::Moving, "✗ Cards: not taken, it is moving", false),
        (
            Outcome::Unsure,
            "– Cards: sent, not confirmed, look there",
            false,
        ),
        (
            because,
            "✗ Cards: not sent, the fleet server can't be reached.",
            false,
        ),
    ] {
        let mut r = Rig::asks(&bash("git push"), (100, 40));
        let a = answer(&mut r, false, "");
        r.app.ask_answered(&a, "Cards", outcome.clone(), r.now);
        r.answers_with(&bash("git push"));
        assert_eq!(r.boxed()[0], said);
        // One that still stands is there again, from the start.
        let next = if over { "Checkout" } else { "Cards" };
        let title = format!("{next} wants to run a command ");
        assert!(r.boxed()[1].starts_with(&title));
        assert_eq!(r.picked(), None, "{outcome:?}");
    }
    // The last one: only what came of it is left, and Enter does nothing.
    let mut one = snap();
    one.sessions.truncate(1);
    let mut r = Rig::of(one, (100, 40));
    r.key(KeyCode::Char(' '));
    r.answers_with(&bash("git push"));
    r.rest();
    let a = answer(&mut r, false, "");
    r.app.ask_answered(&a, "Cards", Outcome::Taken, r.now);
    assert_eq!(r.boxed(), ["✓ Cards allowed, it runs"]);
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert_eq!(r.footer(), "esc to close");
    // Closed before the answer came: it is said all the same.
    let mut r = Rig::asks(&bash("git push"), (100, 40));
    let a = answer(&mut r, false, "");
    r.key(KeyCode::Esc);
    assert!(!r.app.peek && r.app.ask.is_none());
    r.app.ask_answered(&a, "Cards", Outcome::Late, r.now);
    let said = r.app.status_now(r.now).unwrap().text.clone();
    assert_eq!(said, "– Cards: answered already, yours not used");
}

#[test]
fn a_click_on_a_choice_is_that_choice_and_enter() {
    let mut r = Rig::of(snap(), (100, 40));
    r.key(KeyCode::Char(' '));
    r.answers_with(&bash("git push"));
    let at = |r: &Rig, text: &str| {
        let (x, y) = find(&r.buffer(), text);
        let area = ratatui::layout::Rect::new(0, 0, r.size.0, r.size.1);
        super::super::ui::hit(&r.app, area, r.now, NOW).at(x, y)
    };
    use crossterm::event::{MouseButton, MouseEventKind};
    let down = MouseEventKind::Down(MouseButton::Left);
    let allow = at(&r, "Allow once");
    assert_eq!(allow, Pointer::Ask(Choice::Allow));
    assert_eq!(r.app.handle_mouse(down, allow.clone(), r.now), Action::None);
    r.rest();
    let on_call = at(&r, "git push");
    assert_eq!(on_call, Pointer::Nothing);
    assert!(matches!(
        r.app.handle_mouse(down, allow, r.now),
        Action::Prompt(a, _) if a.allow
    ));

    // The wheel reads on; a choice that isn't there yet can't be clicked.
    let mut r = Rig::asks(&bash(&script()), (100, 40));
    assert_eq!(at(&r, "Allow once"), Pointer::Nothing);
    for _ in 0..60 {
        r.app
            .handle_mouse(MouseEventKind::ScrollDown, Pointer::Nothing, r.now);
        r.screen();
    }
    assert_eq!(r.picked(), None);
    assert_eq!(at(&r, "Allow once"), Pointer::Ask(Choice::Allow));
    // → opens the session, with nothing picked and on an empty Deny, and back from there the box is
    // beside the list.
    for (key, opens) in [(None, true), (Some(KeyCode::Up), true)] {
        let mut r = Rig::asks(&bash("ls"), (100, 40));
        key.map(|k| r.key(k));
        let a = r.key(KeyCode::Right);
        assert_eq!(
            matches!(a, Action::Attach(s) if s.info.session_id == "cards"),
            opens
        );
        assert!(!r.app.peek && r.picked().is_none());
    }
    let mut r = Rig::asks(&bash("ls"), (100, 40));
    r.key(KeyCode::Up);
    r.key(KeyCode::Char('a'));
    assert_eq!(r.key(KeyCode::Right), Action::None, "in the words");
}

/// Without both sides knowing how, there is the way to the session, as ever.
#[test]
fn where_it_cant_be_answered_the_box_is_the_old_one() {
    for which in 0..4 {
        let mut s = snap();
        match which {
            0 => s.server_capabilities = vec!["prompt_answers".into()],
            1 => s.machines[0].capabilities = vec!["prompt_answers".into()],
            2 => s.sessions[0].info.prompt_hooks.clear(),
            _ => s.sessions[0].offline_since = Some(NOW - 1000),
        }
        let mut r = Rig::of(s, (100, 40));
        r.key(KeyCode::Char(' '));
        assert!(r.app.peek && r.app.ask.is_none(), "{which}");
        assert_eq!(r.app.ask_wanted(r.now), None);
        assert!(r.has("❯ reply") && !r.has("Allow"), "{which}");
        let there = r.has("Its permission prompt can only be answered in the session.");
        assert_eq!(there, which == 2, "{which}");
    }
}

/// A prompt that comes up while a reply is being typed takes nothing away.
#[test]
fn a_reply_being_typed_stays() {
    let mut s = snap();
    s.sessions[0].info.prompt_hooks.clear();
    let mut r = Rig::of(s, (100, 40));
    r.key(KeyCode::Char(' '));
    r.key(KeyCode::Char('a'));
    r.app.set_snapshot(snap());
    assert!(r.app.ask.is_none() && r.has("❯ a"));
    r.key(KeyCode::Backspace);
    assert!(r.app.ask.is_some());
}

#[test]
fn a_prompt_that_cant_be_read_is_asked_for_again() {
    let mut r = Rig::of(snap(), (100, 40));
    r.key(KeyCode::Char(' '));
    assert!(r.has("reading what it asks…"));
    assert!(r.app.ask_wanted(r.now).is_some());
    assert_eq!(r.app.ask_wanted(r.now), None, "once");
    r.app.ask_read("p-other", Err("no".into()), r.now);
    assert!(r.has("reading what it asks…"), "another one's");
    r.app.ask_read("p-cards", Err("it is away".into()), r.now);
    assert!(r.has("What it asks could not be read: it is away"));
    assert_eq!(r.app.ask_wanted(r.now), None);
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    r.now += Duration::from_secs(6);
    r.answers_with(&bash("git push"));
    assert!(r.has("Allow once"));
    // Nothing is sent into nowhere.
    r.rest();
    r.app.connected = false;
    r.key(KeyCode::Down);
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert!(!r.has("sent…"));
}

/// A link to a session that stands at a prompt opens the box, not the session.
#[test]
fn a_link_to_a_session_at_a_prompt_opens_the_box() {
    let mut r = Rig::of(snap(), (100, 40));
    r.app.select(&RowId::Session("cards".into()));
    for (id, asks) in [("checkout", true), ("search", false)] {
        if !asks {
            r.gone(id, |_| {});
        }
        r.app.peek = false;
        r.app.ask = None;
        let from = r.app.snap.sessions[0].clone();
        let end = super::super::relay::End::Open(id.into());
        r.app.follow(&from, &end, Vec::new());
        let a = r.app.open_linked(r.now);
        assert_eq!(matches!(a, Action::Attach(_)), !asks, "{id}");
        assert_eq!(
            r.app.ask.as_ref().map(|a| a.session.as_str()),
            asks.then_some(id)
        );
    }
    // On the way back it is the session that was left.
    let from = r.app.snap.sessions[2].clone();
    let back = vec!["cards".into()];
    r.app
        .follow(&from, &super::super::relay::End::Returned, back);
    assert!(matches!(r.app.open_linked(r.now), Action::Attach(_)));
}

/// The cursor on the first session for a while, and what it asks shown beside the list.
fn beside(hook: &Value, size: (u16, u16)) -> Rig {
    let mut r = Rig::of(snap(), size);
    r.app.ask_sync();
    r.rests();
    r.answers_with(hook);
    r
}

impl Rig {
    /// The cursor stays where it is, long enough for a look at what is asked there.
    fn rests(&mut self) {
        assert_eq!(self.app.ask_wanted(self.now), None, "it may only pass by");
        self.now += Duration::from_millis(150);
    }

    fn cursor(&self) -> Option<&str> {
        self.app.selected.as_ref().and_then(RowId::session_id)
    }

    /// The rows of the box with its border.
    fn height(&self) -> usize {
        let n = self.boxed().len();
        if n == 0 {
            0
        } else {
            n + 2
        }
    }
}

#[test]
fn the_box_shows_beside_the_list_and_takes_no_key_but_tab() {
    let hook = bash("git push");
    let shown = |size| {
        let r = beside(&hook, size);
        assert!(!r.app.peek);
        r
    };
    let r = shown((49, 44));
    let want = "\
Cards wants to run a command           1 of 3

git push

  Allow once
  Deny";
    assert_eq!(r.boxed().join("\n"), want);
    assert_eq!(r.footer(), "tab to answer · enter opens the session");
    assert!(r.screen().contains(super::super::ui::PLACEHOLDER));
    assert!(r.screen().contains("Search"), "the list is there");

    // Letters, a number and a space among them go to the new-session line.
    let mut r = shown((100, 40));
    r.rest();
    for c in "y1a b?".chars() {
        assert_eq!(r.key(KeyCode::Char(c)), Action::None);
    }
    assert_eq!(r.app.input.text, "y1a b?");
    assert!(!r.app.peek && r.has("Allow once") && r.picked().is_none());
    // With that typed, tab doesn't step in, and what is pasted goes there too.
    r.key(KeyCode::Tab);
    r.app.paste(" more", r.now);
    assert!(!r.app.peek && r.app.input.text == "y1a b? more");
    assert!(matches!(r.key(KeyCode::Enter), Action::Dispatch { .. }));

    // Enter and → open the session.
    for k in [KeyCode::Enter, KeyCode::Right] {
        let mut r = shown((100, 40));
        r.rest();
        assert!(matches!(r.key(k), Action::Attach(s) if s.info.session_id == "cards"));
    }
    // The cursor goes on, and the box with it: no other prompt takes its place on the way.
    let mut r = shown((100, 40));
    r.key(KeyCode::Down);
    assert_eq!((r.cursor(), r.height()), (Some("checkout"), 0));
    use crossterm::event::MouseEventKind;
    let mut r = shown((100, 40));
    r.app
        .handle_mouse(MouseEventKind::ScrollDown, Pointer::Nothing, r.now);
    assert_eq!(r.cursor(), Some("checkout"));
    // Ctrl+X is for the row, as ever.
    let mut r = shown((100, 40));
    let x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    r.app.handle_key(x, r.now);
    assert!(r.footer().starts_with("ctrl+x to confirm"));
    // Space steps in with nothing picked, and Esc is out again, with the box still there.
    let mut r = shown((100, 40));
    r.rest();
    r.key(KeyCode::Char(' '));
    assert!(r.app.ask_in() && r.has("Allow once") && r.picked().is_none());
    r.key(KeyCode::Down);
    assert!(r.picked().is_some());
    r.key(KeyCode::Esc);
    assert!(!r.app.peek && r.has("Allow once") && r.picked().is_none());
    assert!(
        matches!(r.key(KeyCode::Enter), Action::Attach(_)),
        "the list's"
    );
    // Nor while something else has the keys, or on a session that asks for nothing.
    let mut r = shown((100, 60));
    r.key(KeyCode::Char('?'));
    assert!(r.app.help && !r.has("Allow once"));
    let mut r = shown((100, 40));
    r.gone("checkout", |_| {});
    r.app.select(&RowId::Session("checkout".into()));
    r.app.ask_sync();
    assert!(r.app.ask.is_none());
    r.key(KeyCode::Tab);
    assert!(!r.app.peek);
}

/// At most a third of the window, and the list keeps some rows.
#[test]
fn the_box_beside_the_list_is_small() {
    let mut said = bash(&script());
    said["tool_input"]["description"] = json!("Build it all");
    let mut seen = 0;
    for hook in [
        bash("git push"),
        said,
        bash("rm a\u{200b}b"),
        bash(&"x\n".repeat(20_000)),
    ] {
        for w in [30, 49, 100] {
            for h in (5..70).step_by(2) {
                let r = beside(&hook, (w, h));
                let height = r.height();
                assert!(height <= h as usize / 3, "{w}x{h}\n{}", r.screen());
                let area = ratatui::layout::Rect::new(0, 0, w, h);
                let hit = super::super::ui::hit(&r.app, area, r.now, NOW);
                assert!(
                    height == 0 || hit.list_rows() >= 5,
                    "{w}x{h}\n{}",
                    r.screen()
                );
                assert!(!r.screen().contains("Make the window larger"));
                seen += usize::from(height > 0);
            }
        }
    }
    assert!(seen > 150, "{seen}");
    // At 80×24 a short one is whole: it can be allowed with tab and enter.
    let mut hook = bash("git push");
    hook["tool_input"]["description"] = json!("Push it");
    let mut r = beside(&hook, (80, 24));
    assert!(r.has("git push It says: Push it"), "{}", r.screen());
    r.rest();
    r.key(KeyCode::Tab);
    assert_eq!(r.picked().as_deref(), Some("Allow once"));
}

/// Fetched only where the cursor rests, one at a time, and an answer for another row is dropped.
#[test]
fn what_is_asked_is_fetched_only_where_the_cursor_rests() {
    let mut r = Rig::of(snap(), (100, 40));
    r.app.ask_sync();
    for k in [KeyCode::Down, KeyCode::Down, KeyCode::Up] {
        assert_eq!(r.app.ask_wanted(r.now), None);
        r.now += Duration::from_millis(100);
        assert_eq!(r.app.ask_wanted(r.now), None);
        r.key(k);
    }
    assert_eq!(r.cursor(), Some("checkout"));
    r.rests();
    let (s, id) = r.app.ask_wanted(r.now).unwrap();
    assert_eq!((s.as_str(), id.as_str()), ("checkout", "p-checkout"));
    // On to the next before the answer is there.
    r.key(KeyCode::Down);
    r.rests();
    r.now += Duration::from_secs(2);
    assert_eq!(r.app.ask_wanted(r.now), None, "one at a time");
    let late = Rig::prompt(&id, &bash("rm late"));
    r.app.ask_read(&id, Ok(vec![late]), r.now);
    assert!(!r.has("rm late") && r.height() == 0);
    assert_eq!(r.app.ask_wanted(r.now).unwrap().1, "p-search");
    // One that couldn't be read says nothing here, and is asked for again.
    r.app.ask_read("p-search", Err("no".into()), r.now);
    assert_eq!((r.height(), r.app.ask_wanted(r.now)), (0, None));
    r.now += Duration::from_secs(6);
    r.answers_with(&bash("git fetch"));
    assert!(r.has("git fetch"));
    // Not fetched again while it stays.
    r.app.set_snapshot(r.app.snap.clone());
    r.now += Duration::from_secs(6);
    assert_eq!(r.app.ask_wanted(r.now), None);
}

/// Tab picks Allow only where all of the call was on the screen for half a second.
#[test]
fn tab_then_enter_allows_only_what_was_there_for_half_a_second() {
    let hook = bash("git push");
    // Right after the cursor arrived.
    for ms in [0, 100, 499] {
        let mut r = beside(&hook, (100, 40));
        r.screen();
        r.now += Duration::from_millis(ms);
        r.key(KeyCode::Tab);
        assert!(r.app.ask_in() && r.picked().is_none(), "{ms}");
        assert_eq!(r.key(KeyCode::Enter), Action::None, "{ms}");
        // Pressed again it picks, as ↓ does.
        r.key(KeyCode::Tab);
        assert_eq!(r.picked().as_deref(), Some("Allow once"));
        r.rest();
        assert!(r.sent(KeyCode::Enter).allow);
    }
    // Before anything was there at all.
    let mut r = Rig::of(snap(), (100, 40));
    r.app.ask_sync();
    r.key(KeyCode::Tab);
    assert!(r.has("reading what it asks…"));
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    r.answers_with(&hook);
    assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));

    let mut r = beside(&hook, (100, 40));
    r.rest();
    r.key(KeyCode::Tab);
    assert_eq!(r.picked().as_deref(), Some("Allow once"));
    let a = r.sent(KeyCode::Enter);
    assert!(a.allow && a.id == "p-cards");
    // The next one comes up in the box with nothing picked: enter does nothing, tab picks.
    r.app.ask_answered(&a, "Cards", Outcome::Taken, r.now);
    r.answers_with(&bash("ls"));
    r.rest();
    for _ in 0..3 {
        assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));
    }
    r.key(KeyCode::Tab);
    assert_eq!(r.sent(KeyCode::Enter).id, "p-checkout");

    // Another session is the cursor's since the last frame: into its box, not the one still there.
    let mut r = beside(&hook, (100, 40));
    r.rest();
    r.app.select(&RowId::Session("checkout".into()));
    r.press(KeyCode::Tab);
    assert_eq!(r.app.ask.as_ref().unwrap().session, "checkout");
    assert_eq!(r.press(KeyCode::Enter), Action::None);

    // Another prompt of the same session under the cursor: from the start.
    let mut r = beside(&hook, (100, 40));
    r.rest();
    let mut s = r.app.snap.clone();
    s.sessions[0].info.prompt_hooks = vec!["p-new".into()];
    r.app.set_snapshot(s);
    assert_eq!(r.height(), 0, "gone at once");
    r.rests();
    r.answers_with(&bash("rm -rf x"));
    r.screen();
    r.now += Duration::from_millis(400);
    r.key(KeyCode::Tab);
    assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));

    // Not there all the time.
    let mut r = beside(&hook, (100, 60));
    r.screen();
    r.now += Duration::from_millis(400);
    r.key(KeyCode::Char('?'));
    r.key(KeyCode::Char('?'));
    assert!(!r.app.help && r.has("Allow once"));
    r.now += Duration::from_millis(200);
    r.key(KeyCode::Tab);
    assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));

    // What can't be allowed isn't picked, whatever was there.
    let mut r = beside(&bash("rm a\u{200b}b"), (100, 40));
    r.rest();
    r.key(KeyCode::Tab);
    assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));
    r.key(KeyCode::Tab);
    assert!(r.picked().unwrap().starts_with("Deny"));
    // A click there steps in, and answers nothing yet.
    let mut r = beside(&hook, (100, 40));
    r.rest();
    let click = crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left);
    let allow = Pointer::Ask(Choice::Allow);
    assert_eq!(
        r.app.handle_mouse(click, allow.clone(), r.now),
        Action::None
    );
    assert!(r.app.ask_in() && r.picked().is_none());
    let a = r.app.handle_mouse(click, allow, r.now);
    assert!(matches!(a, Action::Prompt(..)));
}

/// The owner stepped in and writes what they think of it: that must not end in a yes.
#[test]
fn words_after_tab_allow_nothing() {
    let hook = bash("rm -rf dist");
    let stepped = || {
        let mut r = beside(&hook, (49, 40));
        r.rest();
        r.key(KeyCode::Tab);
        assert_eq!(r.picked().as_deref(), Some("Allow once, with the delete"));
        r.now += Duration::from_millis(600);
        r
    };
    let nothing = |r: &mut Rig, what: &str| {
        for wait in [0, 100, 600] {
            r.now += Duration::from_millis(wait);
            assert_eq!(r.key(KeyCode::Enter), Action::None, "{what}");
            assert_eq!(r.picked(), None, "{what}");
        }
        // Tab picks nothing any more, here and from the list.
        for from_list in [false, true] {
            if from_list {
                r.key(KeyCode::Esc);
                r.rest();
            }
            r.key(KeyCode::Tab);
            assert!(r.app.ask_in() && r.picked().is_none(), "{what}");
            assert_eq!(r.key(KeyCode::Enter), Action::None, "{what}");
        }
        // ↓ is Deny, and Allow is over that.
        r.key(KeyCode::Down);
        assert!(r.picked().unwrap().starts_with("Deny"), "{what}");
        r.key(KeyCode::Up);
        assert!(r.sent(KeyCode::Enter).allow, "{what}");
    };
    for words in ["n", "y", "no, use the branch", "1"] {
        let mut r = stepped();
        for a in r.types(words, Some(60)) {
            assert_eq!(a, Action::None);
        }
        let hint = "no letter answers: ↓ to Deny, then type why";
        assert_eq!(r.footer(), hint, "{words}");
        nothing(&mut r, words);
    }
    for text in ["no, use the branch", "no\n", "\t\n", ""] {
        let mut r = stepped();
        assert_eq!(r.app.paste(text, r.now), Action::None);
        assert_eq!(r.footer(), "not pasted: ↓ to Deny, then paste");
        assert!(r.app.input.text.is_empty());
        nothing(&mut r, text);
    }
    // Other keys that do nothing there.
    let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for key in [
        plain(KeyCode::Backspace),
        plain(KeyCode::Left),
        plain(KeyCode::F(5)),
        plain(KeyCode::PageDown),
        plain(KeyCode::Char(' ')),
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
        KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
    ] {
        let mut r = stepped();
        assert_eq!(r.app.handle_key(key, r.now), Action::None, "{key:?}");
        r.screen();
        r.app.status = None;
        assert_eq!(r.picked(), None, "{key:?}");
        assert_eq!(r.key(KeyCode::Enter), Action::None, "{key:?}");
    }
}

/// What the hint says is what happens: ↓ goes to Deny, and then the line says what Enter does.
#[test]
fn after_a_letter_or_a_paste_the_first_down_is_deny() {
    let thirty = (1..=30).map(|n| format!("rm -rf dist/{n}"));
    let thirty = thirty.collect::<Vec<_>>().join("\n");
    // Short, long and read to its end, and long with more to read.
    for (command, height, read) in [
        ("rm -rf dist", 40, true),
        (&thirty, 24, true),
        (&thirty, 24, false),
    ] {
        for how in ["n", "marked paste", "paste as keys"] {
            for up in [0, 1, 2] {
                let mut r = beside(&bash(command), (49, height));
                r.rest();
                r.key(KeyCode::Tab);
                for _ in 0..60 {
                    if read && r.picked().is_none() {
                        r.key(KeyCode::Tab);
                    }
                }
                assert_eq!(r.picked().is_some(), read, "{}", r.screen());
                r.now += Duration::from_millis(600);
                match how {
                    "n" => drop(r.key(KeyCode::Char('n'))),
                    "marked paste" => drop(r.app.paste("no, use the branch\n", r.now)),
                    _ => drop(r.types("no, use the branch\n", None)),
                }
                assert!(r.footer().contains("↓ to Deny"), "{how}: {}", r.footer());
                // Scrolled back, too.
                for _ in 0..up {
                    r.app.ask_wheel(-1);
                    r.screen();
                }
                r.key(KeyCode::Down);
                let picked = r.picked();
                assert_eq!(picked.as_deref().map(|p| &p[..4]), Some("Deny"), "{how}");
                let line = r.footer();
                assert!(
                    line.starts_with("enter to deny · or type why"),
                    "{how}: {line}"
                );
                r.now += Duration::from_millis(100);
                assert!(!r.sent(KeyCode::Enter).allow, "{how}");
            }
        }
    }
    // Reading on goes with the other keys.
    let mut r = beside(&bash(&thirty), (49, 24));
    r.rest();
    r.key(KeyCode::Tab);
    r.key(KeyCode::Char('n'));
    r.now += Duration::from_secs(7);
    assert_eq!(r.footer(), "↓ deny · space to read on · → open · esc");
    for _ in 0..9 {
        r.key(KeyCode::Char(' '));
    }
    assert!(r.has("of 30") && r.footer().starts_with("↓ deny · →"));
    r.key(KeyCode::Down);
    r.key(KeyCode::Up);
    assert!(r.picked().unwrap().starts_with("Allow once, with the 30"));
}

/// An Enter that is refused says so, but not one that is a part of a paste.
#[test]
fn an_enter_that_comes_too_soon_says_so() {
    let hook = bash("rm -rf dist");
    let said = "not sent: enter again";
    // In one go with the key before it.
    for k in [KeyCode::Tab, KeyCode::Down] {
        let mut r = Rig::asks(&hook, (49, 40));
        r.press(k);
        assert_eq!(r.key(KeyCode::Enter), Action::None);
        assert_eq!(r.footer(), said);
        assert!(r.sent(KeyCode::Enter).allow);
        assert!(!r.screen().contains(said));
    }
    // Before it stood there for half a second.
    let mut r = beside(&hook, (49, 40));
    r.screen();
    r.now += Duration::from_millis(100);
    for k in [KeyCode::Tab, KeyCode::Down] {
        r.key(k);
    }
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert_eq!(r.footer(), said);
    // Another key: the line says again what Enter does.
    r.key(KeyCode::Down);
    assert!(r.footer().starts_with("enter to deny"), "{}", r.footer());
    // Right after a letter.
    let mut r = Rig::asks(&hook, (49, 40));
    for k in [KeyCode::Char('n'), KeyCode::Down, KeyCode::Up] {
        r.key(k);
    }
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert_eq!(r.footer(), said);
    // With the last letter of the words in one go, which may be the owner's.
    let mut r = Rig::asks(&hook, (49, 40));
    for k in [KeyCode::Char('n'), KeyCode::Down, KeyCode::Char('n')] {
        r.key(k);
        r.now += Duration::from_millis(200);
    }
    r.press(KeyCode::Char('o'));
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert_eq!(r.footer(), said);
    assert_eq!(r.sent(KeyCode::Enter).words.as_deref(), Some("no"));
    // With letters it is a paste.
    for text in [
        "\tno, use the branch\n",
        "\tno\t\n",
        "\t\tno\n",
        "\t\nno\n",
        "no\n",
    ] {
        for apart in [None, Some(5)] {
            if apart.is_some() && text.contains("\t\n") && !text.contains("no\t") {
                continue;
            }
            let mut r = Rig::asks(&hook, (49, 40));
            r.types(text, apart);
            assert!(!r.screen().contains(said), "{text:?} {apart:?}");
        }
    }
}

/// Typed slowly by hand, or a paste that comes as keys where the terminal doesn't mark it.
#[test]
fn a_paste_that_comes_as_keys_allows_nothing() {
    let hook = bash("rm -rf dist");
    for text in [
        "\tno, use the branch\n",
        "\tn\n",
        "\tno\t\n",
        "\tno\t\n\t\n",
        "\t\n",
        "\tone\n\ttwo\n\t\n",
        "\t\tno\t\n",
    ] {
        // All at once, and in pieces with a frame after each key: then two keys alone are Tab, Enter.
        for apart in [None, Some(1), Some(20), Some(300)] {
            for inside in [false, true] {
                if apart.is_some() && text == "\t\n" {
                    continue;
                }
                let mut r = beside(&hook, (49, 40));
                r.rest();
                if inside {
                    r.key(KeyCode::Tab);
                    r.now += Duration::from_millis(600);
                }
                for a in r.types(text, apart) {
                    let yes = matches!(&a, Action::Prompt(a, _) if a.allow);
                    assert!(!yes, "{text:?} {apart:?} {inside}");
                    assert!(apart.is_some() || a == Action::None, "{text:?}");
                }
            }
        }
    }
}

/// What stood there before a session was open isn't in sight for long when it is back.
#[test]
fn after_a_session_was_open_the_half_second_starts_again() {
    let hook = bash("rm -rf dist");
    for opens in [KeyCode::Enter, KeyCode::Right] {
        for ends in [Ok(()), Err(())] {
            let mut r = beside(&hook, (100, 40));
            r.rest();
            assert!(matches!(r.press(opens), Action::Attach(_)));
            assert_eq!(super::super::away(&mut r.app, |_| ends), ends);
            r.now += Duration::from_secs(60);
            r.screen();
            r.now += Duration::from_millis(50);
            r.key(KeyCode::Tab);
            assert_eq!(r.picked(), None);
            assert_eq!(r.key(KeyCode::Enter), Action::None);
        }
    }
}

#[test]
fn tab_goes_on_reading_where_the_small_box_ended() {
    let start = |ms: u64| {
        let mut r = beside(&bash(&script()), (49, 40));
        assert!(
            r.has(" 1 echo line-1 ") && !r.has("line-20"),
            "{}",
            r.screen()
        );
        let small = r.height();
        r.now += Duration::from_millis(ms);
        r.key(KeyCode::Tab);
        assert!(r.app.ask_in() && r.picked().is_none() && r.height() > small);
        r
    };
    let mut r = start(600);
    assert!(
        !r.has(" 1 echo line-1 ") && r.has("after the last line"),
        "{}",
        r.screen()
    );
    let mut n = 0;
    while r.picked().is_none() {
        assert_eq!(r.key(KeyCode::Enter), Action::None);
        r.key(KeyCode::Tab);
        n += 1;
        assert!(n < 45);
    }
    assert_eq!(
        r.picked().as_deref(),
        Some("Allow once, with the 2 deletes")
    );
    assert!(r.has("40 echo line-40"));
    // It only just came up: from the first line.
    let r = start(100);
    assert!(r.has(" 1 echo line-1 "), "{}", r.screen());
}

#[test]
fn a_prompt_that_goes_takes_the_box_beside_the_list_with_it() {
    let mut r = beside(&bash("git push"), (100, 40));
    r.rest();
    r.gone("cards", |_| {});
    assert_eq!(r.height(), 0);
    assert!(!r.screen().contains("answered already"));
    assert!(r.app.ask.is_none() && r.app.status_now(r.now).is_none());
    assert_eq!(r.cursor(), Some("cards"));
    // An answer on its way, with the box left: nothing asks for a second one meanwhile.
    let mut r = beside(&bash("git push"), (100, 40));
    r.rest();
    r.key(KeyCode::Tab);
    let a = r.sent(KeyCode::Enter);
    r.key(KeyCode::Esc);
    assert_eq!(r.height(), 0);
    r.app.ask_answered(&a, "Cards", Outcome::Unsure, r.now);
    let said = r.app.status_now(r.now).unwrap().text.clone();
    assert_eq!(said, "– Cards: sent, not confirmed, look there");
    r.rests();
    r.answers_with(&bash("git push"));
    assert!(r.has("Allow once"), "it still stands");
}

/// As long as the server takes, and as many lines: they can be sent, shortened and gone through.
#[test]
fn long_words_for_a_deny_scroll() {
    for (text, h) in [
        ("word ".repeat(400), 24),
        ("line\n".repeat(400), 24),
        ("x".repeat(470), 24),
        ("a\nb\nc\nd\ne\nf\ng\n".into(), 24),
        ("word ".repeat(400), 18),
    ] {
        for hook in [bash("git push"), bash(&script())] {
            let mut r = Rig::asks(&hook, (80, h));
            r.key(KeyCode::Up);
            r.app.paste(&text, r.now);
            r.key(KeyCode::Char('Z'));
            r.rest();
            let what = format!("{h} {:.12}\n{}", text, r.screen());
            assert!(r.has("❯ Deny") && r.has("rows ") || r.has("row "), "{what}");
            let max = text.chars().count() >= 2000;
            assert_eq!(r.has("Z"), !max, "{what}");
            r.key(KeyCode::Backspace);
            assert!(!r.has("Z") && r.has("❯ Deny"), "{what}");
            // The cursor goes through them before ↑ leaves for another choice.
            let end = r.boxed();
            r.key(KeyCode::Up);
            r.key(KeyCode::Up);
            r.key(KeyCode::Up);
            r.key(KeyCode::Up);
            assert!(
                r.picked().unwrap().starts_with("Deny") && r.boxed() != end,
                "{what}"
            );
            let a = r.sent(KeyCode::Enter);
            assert!(!a.allow);
            let n = a.words.unwrap().chars().count();
            assert!(n > 10 && n <= 2000, "{n}");
        }
    }
}

/// Where there is little room, a session at a prompt says more of what it asks, and not where it is.
/// What a session last told its owner has its own line, and its prompt is still what it waits for.
#[test]
fn news_of_a_session_at_a_prompt_stands_beside_its_box() {
    let mut s = snap();
    for i in s.sessions.iter_mut().map(|s| &mut s.info) {
        i.needs = Some("approve Bash: ./gradlew test".into());
        i.news = Some(SessionNews {
            text: format!("{} is on your phone", i.name),
            at: 7,
            seen: false,
        });
    }
    for (w, h) in [(49, 24), (49, 40), (100, 24), (100, 40)] {
        let mut r = Rig::of(s.clone(), (w, h));
        r.app.ask_sync();
        r.rests();
        r.answers_with(&bash("git push"));
        r.rest();
        let both = |r: &Rig| {
            let screen = r.screen();
            let at = |t: &str| screen.lines().position(|l| l.contains(t));
            let row = at("❯ ✻ Cards ").unwrap_or_else(|| panic!("{w}x{h}\n{screen}"));
            let rows: Vec<&str> = screen.lines().collect();
            assert!(
                rows[row].contains("approve Bash: ./gradlew test"),
                "{screen}"
            );
            assert_eq!(rows[row + 1].trim(), "Cards is on your phone", "{screen}");
            assert!(at("╭").unwrap() > row + 1, "{screen}");
            assert!(r.has("Cards wants to run a command") && r.has("git push"));
            assert!(r.has("Allow once") && r.has("Deny"), "{screen}");
        };
        both(&r);
        assert_eq!(r.footer().split(" · ").next(), Some("tab to answer"));
        r.key(KeyCode::Tab);
        both(&r);
        // Seen, it goes from there.
        let mut one = r.app.snap.clone();
        one.sessions[0].info.news.as_mut().unwrap().seen = true;
        r.app.set_snapshot(one);
        assert!(!r.screen().contains("Cards is on your phone"));
        assert!(r.screen().contains("approve Bash: ./gradlew test"));
        assert_eq!(r.picked().as_deref(), Some("Allow once"));
        assert!(r.sent(KeyCode::Enter).allow);
    }
}

#[test]
fn a_narrow_row_at_a_prompt_gives_the_machines_room_to_the_command() {
    let mut s = snap();
    let needs = "approve Bash: ./gradlew :app:testDebugUnitTest";
    s.sessions[0].info.needs = Some(needs.into());
    s.sessions[1].info.prompt_hooks.clear();
    s.sessions[1].info.waiting_for = Some("input needed".into());
    let row = |w: u16, name: &str| {
        let r = Rig::of(s.clone(), (w, 40));
        let screen = r.screen();
        let row = screen
            .lines()
            .find(|l| l.contains(name) && l.contains("1m"));
        row.unwrap().to_owned()
    };
    assert!(!row(49, "Cards").contains("mini-2"));
    assert!(
        row(49, "Cards").contains("approve Bash: ./gradlew"),
        "{}",
        row(49, "Cards")
    );
    assert!(row(49, "Checkout").contains("mini-2"));
    assert!(row(100, "Cards").contains("mini-2") && row(100, "Cards").contains(needs));
    // The ages stay under each other.
    assert_eq!(
        row(49, "Cards").trim_end().chars().count(),
        row(49, "Checkout").trim_end().chars().count()
    );
}

impl Rig {
    /// Whether the view may start itself again on a newer version, `quiet` ms after the last key.
    fn may_restart(&self, quiet: u64) -> bool {
        super::super::may_restart(&self.app, Duration::from_millis(quiet), self.now)
    }

    /// The view that the newer version starts in this one's place, with the same list.
    fn restarted(&self) -> Rig {
        let kept = serde_json::to_string(&self.app.kept()).unwrap();
        let mut app = App::new(None);
        app.restore(serde_json::from_str(&kept).unwrap());
        app.connected = true;
        app.width = self.size.0;
        app.set_snapshot(self.app.snap.clone());
        Rig {
            app,
            now: self.now,
            size: self.size,
        }
    }
}

const LONG_STILL: u64 = 60_000;

#[test]
fn no_other_version_takes_over_while_the_owner_is_in_the_box() {
    let hook = bash("git push");
    // Only there beside the list, it holds nothing back.
    let mut r = beside(&hook, (100, 40));
    r.rest();
    assert!(r.has("Allow once") && r.may_restart(LONG_STILL));
    let still = STILL.as_millis() as u64;
    assert!(r.may_restart(still) && !r.may_restart(still - 1));
    // Stepped in, with one picked, and with words for a Deny.
    r.key(KeyCode::Char(' '));
    assert!(r.picked().is_none() && !r.may_restart(LONG_STILL));
    r.key(KeyCode::Down);
    assert!(r.picked().is_some() && !r.may_restart(LONG_STILL));
    r.key(KeyCode::Down);
    r.types("no", Some(200));
    assert!(r.picked().unwrap().starts_with("Deny") && !r.may_restart(LONG_STILL));
    // Out again.
    r.key(KeyCode::Esc);
    assert!(r.has("Allow once") && r.may_restart(LONG_STILL));
}

#[test]
fn no_other_version_takes_over_before_it_is_known_what_came_of_an_answer() {
    let hook = bash("git push");
    let sent = || {
        let mut r = beside(&hook, (100, 40));
        r.rest();
        r.key(KeyCode::Tab);
        let a = r.sent(KeyCode::Enter);
        r.key(KeyCode::Esc);
        r.now += Duration::from_secs(60);
        assert!(!r.app.peek && !r.may_restart(LONG_STILL), "on its way");
        r.app.unreadable = true;
        assert!(!r.may_restart(LONG_STILL), "on its way");
        r.app.unreadable = false;
        (r, a)
    };
    // The line that says what came of it is over.
    let came = |r: &mut Rig, a: &Answer, outcome| {
        r.app.ask_answered(a, "Cards", outcome, r.now);
        r.now += Duration::from_secs(60);
    };
    // Taken, and the list still has the prompt: the next version would show it as one that waits.
    let (mut r, a) = sent();
    came(&mut r, &a, Outcome::Taken);
    assert!(!r.may_restart(LONG_STILL));
    // Never, where the server is a newer one whose list this version can't read.
    r.app.unreadable = true;
    assert!(r.may_restart(LONG_STILL));
    r.app.unreadable = false;
    r.gone("cards", |_| {});
    assert!(r.may_restart(LONG_STILL));
    // Nobody knows: so for as long as it is there, also while its machine is away.
    let (mut r, a) = sent();
    came(&mut r, &a, Outcome::Unsure);
    assert!(!r.may_restart(LONG_STILL));
    r.app.unreadable = true;
    assert!(!r.may_restart(LONG_STILL));
    r.app.unreadable = false;
    let mut away = r.app.snap.clone();
    away.sessions[0].offline_since = Some(NOW);
    r.app.set_snapshot(away);
    assert!(!r.may_restart(LONG_STILL));
    r.gone("cards", |_| {});
    assert!(r.may_restart(LONG_STILL));
    // The prompt is gone before the server says a word, which is still to be told.
    let (mut r, a) = sent();
    r.gone("cards", |_| {});
    assert!(!r.may_restart(LONG_STILL));
    came(&mut r, &a, Outcome::Late);
    assert!(r.may_restart(LONG_STILL));
    // It is known that it wasn't used.
    let (mut r, a) = sent();
    came(&mut r, &a, Outcome::Offline);
    assert!(r.may_restart(LONG_STILL));
}

#[test]
fn after_a_change_of_version_everything_counts_as_unseen() {
    let hook = bash("git push");
    let mut r = beside(&hook, (100, 40));
    r.rest();
    r.key(KeyCode::Tab);
    assert!(r.picked().is_some());
    r.key(KeyCode::Esc);
    // The same row, and what it asks is fetched anew.
    let mut r = r.restarted();
    assert_eq!(r.cursor(), Some("cards"));
    assert!(!r.app.peek && !r.has("Allow once"));
    r.rests();
    r.answers_with(&hook);
    assert!(r.has("Allow once") && r.picked().is_none());
    // Half a second again.
    r.now += Duration::from_millis(400);
    r.key(KeyCode::Tab);
    assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));

    // Keys typed while it started: the box isn't there yet.
    let mut r = beside(&hook, (100, 40));
    r.rest();
    let mut r = r.restarted();
    for k in [KeyCode::Tab, KeyCode::Enter] {
        assert_eq!(r.press(k), Action::None);
    }
    r.answers_with(&hook);
    assert_eq!((r.key(KeyCode::Enter), r.picked()), (Action::None, None));

    // A long call that was read to its end is read again.
    let mut r = Rig::asks(&bash(&script()), (49, 40));
    while r.has("after the last line") {
        r.key(KeyCode::Down);
    }
    r.key(KeyCode::Esc);
    let mut r = r.restarted();
    r.rests();
    r.answers_with(&bash(&script()));
    r.key(KeyCode::Char(' '));
    assert!(r.has(" 1 echo line-1 ") && r.has("after the last line"));
    r.rest();
    r.key(KeyCode::Up);
    assert!(r.picked().unwrap().starts_with("Deny"));

    // An answer sent just before isn't sent again, nor is its prompt there.
    let mut r = beside(&hook, (100, 40));
    r.rest();
    r.key(KeyCode::Tab);
    let a = r.sent(KeyCode::Enter);
    r.key(KeyCode::Esc);
    r.app.ask_answered(&a, "Cards", Outcome::Taken, r.now);
    r.gone("cards", |_| {});
    r.now += Duration::from_secs(60);
    assert!(r.may_restart(LONG_STILL));
    let mut r = r.restarted();
    assert_eq!(r.app.ask_wanted(r.now), None);
    assert!(r.app.ask.is_none() && r.app.ask_flying.is_empty());
    r.key(KeyCode::Tab);
    assert!(!r.app.peek);
}

#[test]
fn a_prompt_is_not_offered_again_while_its_answer_is_on_its_way() {
    let hook = bash("git push");
    let sent = |snap| {
        let mut r = Rig::of(snap, (100, 40));
        r.app.ask_sync();
        r.rests();
        r.answers_with(&hook);
        r.rest();
        r.key(KeyCode::Tab);
        let a = r.sent(KeyCode::Enter);
        r.key(KeyCode::Esc);
        r.key(KeyCode::Char(' '));
        (r, a)
    };
    let (mut r, a) = sent(snap());
    // The box as it was left, and nothing that is typed there goes to the session.
    assert!(r.has("Allow once  sent…"), "{}", r.screen());
    assert_eq!(r.app.ask_wanted(r.now), None);
    for sent in r.types("no, wait\n", Some(700)) {
        assert_eq!(sent, Action::None);
    }
    assert!(r.app.paste("no, wait", r.now) == Action::None && r.app.reply.is_empty());
    assert_eq!(r.key(KeyCode::Enter), Action::None);
    assert!(r.has("Allow once  sent…"), "{}", r.screen());
    // Also when the list is without the prompt already: the agent leaves it out at once.
    r.key(KeyCode::Esc);
    let was = r.app.snap.clone();
    r.gone("cards", |_| {});
    r.key(KeyCode::Char(' '));
    assert!(r.has("Allow once  sent…"), "{}", r.screen());
    for sent in r.types("no\n", Some(700)) {
        assert_eq!(sent, Action::None);
    }
    r.app.set_snapshot(was);
    // And where a link leads there.
    let from = r.app.snap.sessions[1].clone();
    let end = super::super::relay::End::Open("cards".into());
    r.app.follow(&from, &end, Vec::new());
    assert_eq!(r.app.open_linked(r.now), Action::None);
    assert!(r.has("Allow once  sent…"), "{}", r.screen());
    // Nor after the answer to another.
    r.key(KeyCode::Esc);
    r.app.select(&RowId::Session("search".into()));
    r.key(KeyCode::Char(' '));
    r.answers_with(&hook);
    r.rest();
    r.key(KeyCode::Down);
    let b = r.sent(KeyCode::Enter);
    r.app.ask_answered(&b, "Search", Outcome::Taken, r.now);
    assert_eq!(r.app.ask.as_ref().unwrap().session, "checkout");
    // It didn't get there: it is offered again, and has to be read again.
    r.key(KeyCode::Esc);
    r.app.ask_answered(&a, "Cards", Outcome::Offline, r.now);
    r.app.select(&RowId::Session("cards".into()));
    r.key(KeyCode::Char(' '));
    r.answers_with(&hook);
    assert!(r.has("Cards wants to run a command") && r.picked().is_none());

    // The session's next one is.
    let mut two = snap();
    two.sessions[0].info.prompt_hooks.push("p-second".into());
    let (mut r, _) = sent(two);
    let next = r.app.ask_wanted(r.now);
    assert_eq!(next, Some(("cards".into(), "p-second".into())));
}

/// It left its worktree before the change of version: the box goes on to say where it is.
#[test]
fn where_a_session_was_seen_goes_over_to_the_next_version() {
    let mut s = snap();
    s.sessions[0].info.cwd = "/home/me/shop/.claude/worktrees/cards".into();
    let mut r = Rig::of(s, (100, 40));
    r.app.set_snapshot(snap());
    let mut r = r.restarted();
    r.app.ask_sync();
    r.rests();
    r.answers_with(&bash("git push"));
    assert!(r.has("in ~/shop"), "{}", r.screen());
}

#[test]
fn with_the_line_of_a_newer_version_all_of_the_box_is_on_the_screen() {
    let (mut besides, mut insides) = (0, 0);
    for w in [49, 100] {
        for h in 5..60 {
            let newer = |mut r: Rig| {
                r.app.newer = Some(Newer::Reopen {
                    version: "9.9.9".into(),
                });
                r.rest();
                r
            };
            // Tab picks Allow only where all of the box was drawn.
            let mut r = newer(beside(&bash("git push"), (w, h)));
            if r.height() > 0 {
                let screen = r.screen();
                r.press(KeyCode::Tab);
                assert!(r.picked().is_some(), "{w}x{h}\n{screen}");
                besides += 1;
            }
            // And in the box nothing can be picked but there.
            for hook in [bash("git push"), bash(&script())] {
                let mut r = newer(Rig::asks(&hook, (w, h)));
                if r.has("Deny") || r.has("Allow once") {
                    let screen = r.screen();
                    r.key(KeyCode::Up);
                    assert!(r.picked().is_some(), "{w}x{h}\n{screen}");
                    insides += 1;
                }
            }
        }
    }
    assert!(besides > 0 && insides > 0);
}

/// The header has a line more when a newer version can't take over: that is the box's, not the list's.
#[test]
fn the_line_of_a_newer_version_leaves_the_list_its_rows() {
    let mut less = 0;
    for hook in [bash("git push"), bash(&script())] {
        for w in [49, 100] {
            for h in 5..60 {
                let mut r = beside(&hook, (w, h));
                let was = r.height();
                r.app.newer = Some(Newer::Reopen {
                    version: "9.9.9".into(),
                });
                let area = ratatui::layout::Rect::new(0, 0, w, h);
                let hit = super::super::ui::hit(&r.app, area, r.now, NOW);
                let (height, screen) = (r.height(), r.screen());
                assert!(height <= was, "{w}x{h}\n{screen}");
                assert!(height == 0 || hit.list_rows() >= 5, "{w}x{h}\n{screen}");
                less += usize::from(height < was);
                // Stepped in, it ends above the footer, and leaves the header and three rows.
                r.app.ask_step_in(false, r.now);
                let screen = r.screen();
                let end = screen.lines().position(|l| l.starts_with('╰'));
                assert!(end.is_none_or(|e| e < h as usize - 1), "{w}x{h}\n{screen}");
                let hit = super::super::ui::hit(&r.app, area, r.now, NOW);
                let rest = screen.contains("pooltime v9.9.9") && hit.list_rows() >= 3;
                assert!(rest || h < 14, "{w}x{h}\n{screen}");
            }
        }
    }
    assert!(less > 0);
}
