//! From the session list to the page, in the window of a made-up shop, with a made-up fleet server.
//! `START_SHOTS=<folder> cargo test --lib view::start::tests::shots -- --ignored` writes the screens of
//! the approved pictures as HTML, drawn by the real code.

use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;

use super::super::model::{GroupKey, RowId};
use super::super::page::tests::shots::screen_html;
use super::super::page::{heads, Read};
use super::super::ui::{render, AMBER};
use super::*;
use crate::fleet::proto::{NeedsYou, SessionState, Snapshot};

const NOW: u64 = 1_800_000_000_000;
const MINUTE: u64 = 60_000;
const BOTH: [(u16, u16); 2] = [(80, 24), (120, 30)];

fn session(name: &str, project: &str, state: &str, minutes: u64) -> Value {
    json!({
        "machine": "mini-1",
        "info": {
            "session_id": format!("s-{name}"), "job_id": name, "name": name, "profile": "claude",
            "project": project, "state": state, "started_at": NOW - minutes * MINUTE,
            "created_at": NOW - minutes * MINUTE, "detail": "the tests are running",
        },
    })
}

fn flat(mut s: Value) -> Value {
    // A row is the session's own fields beside its machine's.
    let info = s["info"].take();
    let mut out = info;
    out["machine"] = s["machine"].clone();
    out
}

fn fleet(sessions: Vec<Value>) -> Snapshot {
    let machine = json!({
        "name": "mini-1", "host": "mini-1", "user": "me", "online": true, "load": {},
        "repos": [{"name": "shop", "path": "/x/shop", "project": "example/shop"}],
        "capabilities": [], "location": "remote",
    });
    let sessions: Vec<Value> = sessions.into_iter().map(flat).collect();
    let v = json!({
        "machines": [machine], "sessions": sessions,
        "server_capabilities": ["lists", "assistant_check"],
    });
    serde_json::from_value(v).unwrap()
}

fn work() -> Vec<Value> {
    vec![
        session("checkout copy", "example/shop", "blocked", 20),
        session("coupon rounding", "example/shop", "working", 12),
        session("search index", "example/blog", "done", 120),
    ]
}

/// The list of shop's assistant with `setup`.
fn list(setup: Value) -> Value {
    let running = match setup["state"] == "approved" {
        true => "on",
        false => "setting_up",
    };
    json!({
        "id": "l1", "profile": "claude", "project": "example/shop", "rev": 3, "made_at": NOW, "now": NOW,
        "about": {"title": "shop", "assistant": "s-Assistant for shop", "running": running},
        "requests": {}, "questions": {}, "messages": {}, "setup": setup,
    })
}

fn reading() -> Value {
    json!({"state": "reading", "started_at": NOW - 2 * MINUTE})
}

fn checked() -> Value {
    json!({
        "project": "example/shop", "profile": "claude", "machine": "mini-1", "has": true,
        "says": "online, has the repository", "missing": [], "before": null,
        "machines": [{"name": "mini-1", "says": "online, has the repository"}],
    })
}

/// `checked` with something missing, in the words that the server has for it.
fn lacks(what: &str) -> Value {
    let mut v = checked();
    let (stops, says, todo) = match what {
        "no_machine" => (
            true,
            "An assistant runs on a second Mac that stays on, so that it goes on while the one you work \
             at sleeps. You have no other machine in pooltime yet.",
            "Add a Mac: pooltime fleet onboard you@that-mac",
        ),
        "address" => (
            true,
            "An assistant can't reach pooltime's server yet: that needs a public https address, as Claude Code \
             calls no other.",
            "How to give it one: https://github.com/chrisjenx/pooltime/blob/main/docs/remote-access.md",
        ),
        "github" => (
            false,
            "GitHub isn't signed in on mini-1. Without it the assistant can't see your issues and pull \
             requests, or whether something is merged.",
            "In a terminal: pooltime ssh mini-1, then gh auth login --insecure-storage",
        ),
        "trust" => (
            false,
            "Claude Code on mini-1 doesn't trust the folder ~/git/shop yet, and starts sessions only in \
             folders it trusts. Starting trusts it: sessions there may then run what is in the repository.",
            "",
        ),
        "plugin" => (
            false,
            "Starting also adds the pooltime plugin to Claude Code on mini-1.",
            "",
        ),
        _ => panic!("{what}"),
    };
    let mut m = json!({"what": what, "stops": stops, "says": says});
    if !todo.is_empty() {
        m["todo"] = json!(todo);
    }
    v["missing"] = json!([m]);
    match what {
        "no_machine" => v = json!({"project": "example/shop", "missing": v["missing"]}),
        "trust" => v["prepare"] = json!({"trust": "~/git/shop"}),
        "plugin" => v["prepare"] = json!({"plugin": true}),
        _ => {}
    }
    v
}

struct Way {
    app: App,
    now: Instant,
    size: (u16, u16),
}

impl Way {
    fn new(here: Here, size: (u16, u16)) -> Way {
        let mut app = App::new(None);
        app.connected = true;
        app.start.here = here;
        app.set_snapshot(fleet(work()));
        let now = Instant::now();
        app.lists_came(Ok(Vec::new()), now);
        Way { app, now, size }
    }

    fn shop(size: (u16, u16)) -> Way {
        Way::new(Here::Repo("example/shop".into()), size)
    }

    /// On the screen of shop, for which the server found `found`.
    fn about(found: Value, size: (u16, u16)) -> Way {
        let mut w = Way::shop(size);
        w.app.select(&RowId::SetUp);
        w.key(KeyCode::Enter);
        w.found(found);
        w
    }

    fn screen(&self) -> String {
        let (w, h) = self.size;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            render(f, &self.app, self.now, NOW);
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        let row = |y| (0..w).map(|x| buf[(x, y)].symbol()).collect::<String>();
        let rows: Vec<String> = (0..h).map(|y| row(y).trim_end().to_owned()).collect();
        rows.join("\n")
    }

    /// Press `code` a while after the last key, and draw.
    fn key(&mut self, code: KeyCode) -> Action {
        self.now += Duration::from_secs(2);
        self.quick(code)
    }

    fn quick(&mut self, code: KeyCode) -> Action {
        self.press(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn ctrl(&mut self, c: char) -> Action {
        self.press(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }

    fn press(&mut self, key: KeyEvent) -> Action {
        let a = self.app.handle_key(key, self.now);
        self.screen();
        a
    }

    fn write(&mut self, text: &str) {
        text.chars().for_each(|c| {
            self.quick(KeyCode::Char(c));
        });
    }

    fn wants(&mut self) -> Option<Do> {
        self.app.start_wanted(self.now)
    }

    fn came(&mut self, c: Came) {
        self.app.start_came(c, self.now);
        self.screen();
    }

    #[track_caller]
    fn looks_up(&mut self) -> (u64, Value) {
        match self.wants() {
            Some(Do::Check {
                n,
                project,
                profile,
                machine,
            }) => (n, json!([project, profile, machine])),
            d => panic!("nothing is looked up: {d:?}"),
        }
    }

    #[track_caller]
    fn found(&mut self, v: Value) {
        let (n, _) = self.looks_up();
        self.came(Came::Checked { n, got: Ok(v) });
    }

    /// What a start says that is wanted now.
    #[track_caller]
    fn begins(&mut self) -> Value {
        match self.wants() {
            Some(Do::Begin { project, body }) => {
                assert_eq!(body["project"], project.as_str());
                body
            }
            d => panic!("nothing starts: {d:?}\n{}", self.screen()),
        }
    }

    fn begun(&mut self, got: Result<String, Option<String>>) {
        let project = "example/shop".into();
        self.came(Came::Begun { project, got });
    }

    /// The lists are `l` now, and the fleet has its session.
    fn lists(&mut self, l: &Value) {
        let mut all = work();
        all.push(session("Assistant for shop", "example/shop", "working", 2));
        self.app.set_snapshot(fleet(all));
        self.app
            .lists_came(Ok(heads(&json!({ "lists": [l] }))), self.now);
        if self.app.on_page() {
            self.app.list_came("l1", Read::of(l, NOW), self.now);
        }
        self.screen();
    }

    /// The colour that `text` begins with.
    fn colour(&self, text: &str) -> Option<Color> {
        let mut term = Terminal::new(TestBackend::new(self.size.0, self.size.1)).unwrap();
        term.draw(|f| {
            render(f, &self.app, self.now, NOW);
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..self.size.1).find_map(|y| {
            let row: Vec<&str> = (0..self.size.0).map(|x| buf[(x, y)].symbol()).collect();
            let at = row.concat().find(text)?;
            let x = row.concat()[..at].chars().count();
            Some(buf[(x as u16, y)].fg)
        })
    }

    #[track_caller]
    fn has(&self, text: &str) {
        let s = self.screen();
        // Where a line ends depends on the window.
        let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains(text), "{text:?} is not in\n{s}");
    }

    #[track_caller]
    fn hasnt(&self, text: &str) {
        let s = self.screen();
        let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(!flat.contains(text), "{text:?} is in\n{s}");
    }
}

#[test]
fn from_the_list_to_its_page_without_typing() {
    for size in BOTH {
        let mut w = Way::shop(size);
        w.has(
            "Assistants + Set up an assistant for shop you say what you want, it runs the sessions",
        );
        // The cursor begins on a session, as ever.
        assert!(w.app.selected.as_ref().unwrap().is_session());
        w.key(KeyCode::Up);
        w.key(KeyCode::Up);
        assert_eq!(w.app.selected, Some(RowId::SetUp));
        w.has("❯ + Set up an assistant for shop");
        w.has("enter to open · ctrl+x to hide");
        w.key(KeyCode::Enter);
        w.has("Runs on looking…");
        w.hasnt("1. ");
        w.found(checked());
        println!("{}", w.screen());
        w.has("Set up an assistant for shop You say what you want. It starts Claude Code sessions");
        w.has("Repository example/shop");
        w.has("Runs on mini-1 online, has the repository");
        w.has("First it only reads,");
        w.has("It uses your Claude plan:");
        w.has("❯ 1. Start reading 2. Another repository…");
        w.hasnt("Another machine");
        // An `enter` that was meant for the list starts nothing.
        w.quick(KeyCode::Enter);
        w.has("not started: enter again");
        assert_eq!(w.wants(), None);
        w.key(KeyCode::Enter);
        let body = w.begins();
        let want = json!({"profile": "claude", "project": "example/shop", "machine": "mini-1"});
        assert_eq!(body, want);
        w.has("Starting on mini-1 · 0s");
        // Once.
        w.key(KeyCode::Enter);
        assert_eq!(w.wants(), None);
        w.begun(Ok("l1".into()));
        assert!(w.app.on_page() && !w.app.on_start());
        w.lists(&list(reading()));
        println!("{}", w.screen());
        w.has("Assistant for shop mini-1 · reading for 2m");
        w.has("It only reads, for a few minutes. Then you get one page to approve.");
        w.has("◦ Issues and pull requests");
        let mut l = reading();
        l["looked"] = json!({"at": NOW, "github": true, "issues": 12, "pulls": 1, "sessions": 2});
        w.lists(&list(l));
        w.has("✓ Issues and pull requests 12 issues and 1 pull request open");
        w.has("✓ Your sessions here 2 sessions");
        w.has("esc to go back · ctrl+x to stop reading");
        // They can leave; the row says how far it is.
        w.key(KeyCode::Esc);
        println!("{}", w.screen());
        w.has("shop reading, then one page to approve mini-1");
        w.has("+ Set up another assistant one for each repository");
        w.lists(&list(
            json!({"state": "ready", "started_at": NOW, "page": {}}),
        ));
        w.has("shop ready: one page for you to approve");
        w.has("2 awaiting input");
        assert_eq!(
            w.app.selected_session().unwrap().info.name,
            "Assistant for shop"
        );
        w.key(KeyCode::Enter);
        assert!(w.app.on_page());
        // Its page is approved by two keys.
        w.lists(&ready());
        w.has("1. Approve and start");
        w.key(KeyCode::Tab);
        let yes = w.key(KeyCode::Enter);
        let Action::Page(super::super::page::Do::Setup { list, .. }) = yes else {
            panic!("not approved: {yes:?}\n{}", w.screen());
        };
        assert_eq!(list, "l1");
    }
}

/// The list with the page of the approved pictures.
fn ready() -> Value {
    let mut l = super::super::page::tests::setup::open_list();
    l["about"]["assistant"] = json!("s-Assistant for shop");
    l
}

/// Each in words of its own, with the one thing to do; what stops a start offers none.
#[test]
fn what_is_missing_stands_there_before_the_start() {
    for size in BOTH {
        for (what, says) in [
            (
                "no_machine",
                "! An assistant runs on a second Mac that stays on",
            ),
            (
                "address",
                "! An assistant can't reach pooltime's server yet: that needs a public https address",
            ),
        ] {
            let mut w = Way::about(lacks(what), size);
            println!("{}", w.screen());
            w.has(says);
            w.has(lacks(what)["missing"][0]["todo"].as_str().unwrap());
            w.has("❯ 1. Look again 2. Another repository…");
            w.hasnt("Start reading");
            w.hasnt("First it only reads");
            w.key(KeyCode::Enter);
            // It was seen to: the same screen goes on.
            w.found(checked());
            w.has("❯ 1. Start reading");
        }
        let mut w = Way::about(lacks("github"), size);
        println!("{}", w.screen());
        w.has("! GitHub isn't signed in on mini-1.");
        w.has("In a terminal: pooltime ssh mini-1, then gh auth login --insecure-storage");
        w.has("❯ 1. Look again 2. Start reading without GitHub 3. Another repository…");
        w.key(KeyCode::Char('2'));
        assert_eq!(w.wants(), None, "a number only goes there");
        w.key(KeyCode::Enter);
        w.begins();

        let mut w = Way::about(lacks("plugin"), size);
        println!("{}", w.screen());
        w.has("Starting also adds the pooltime plugin to Claude Code on mini-1.");
        w.has("❯ 1. Start reading");
        w.key(KeyCode::Enter);
        assert_eq!(w.begins()["prepare"], json!({"plugin": true}));
    }
}

/// On the one Mac they have, that it sleeps is said in full in every window, and what that means where it fits.
#[test]
fn a_machine_that_sleeps_says_so() {
    let mut v = checked();
    (v["machine"], v["says"]) = ("laptop".into(), "works only while this Mac is awake".into());
    v["asleep"] = "asleep, nothing is lost: it goes on after".into();
    for size in [(120, 40), (80, 24), (60, 24), (44, 30)] {
        let mut w = Way::about(v.clone(), size);
        let text = w.screen().split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            text.contains("works only while this Mac is awake"),
            "{size:?}: {text}"
        );
        assert!(text.contains("1. Start reading"), "{size:?}: {text}");
        assert!(!text.contains("! Runs on"), "{size:?}: {text}");
        let meant = text.contains("asleep, nothing is lost: it goes on after");
        assert!(meant || size.1 <= 24, "{size:?}: {text}");
        w.key(KeyCode::Enter);
        w.begins();
    }
}

#[test]
fn a_folder_is_trusted_only_by_a_yes_to_what_was_read() {
    for size in BOTH {
        let mut w = Way::about(lacks("trust"), size);
        println!("{}", w.screen());
        w.has("doesn't trust the folder ~/git/shop yet");
        w.has("sessions there may then run what is in the repository.");
        // What it costs is there wherever it can be started.
        w.has("It uses your Claude plan");
        w.has("❯ 1. Trust the folder and start reading");
        w.hasnt("2. Start");
        // A click is no yes.
        let click = MouseEventKind::Down(MouseButton::Left);
        w.app
            .handle_mouse(click, super::super::app::Pointer::Start(0), w.now);
        assert_eq!(w.wants(), None);
        w.key(KeyCode::Enter);
        assert_eq!(w.begins()["prepare"], json!({"trust": "~/git/shop"}));
    }
    // Without GitHub too: both are said.
    let mut both = lacks("trust");
    let github = lacks("github")["missing"][0].clone();
    both["missing"].as_array_mut().unwrap().push(github);
    let w = Way::about(both, (80, 24));
    println!("{}", w.screen());
    w.has("! GitHub isn't signed in on mini-1.");
    w.has("doesn't trust the folder ~/git/shop yet");
    w.has("2. Trust the folder and start reading without GitHub");
    // Where it can't all be read there is no yes.
    let mut w = Way::about(lacks("trust"), (40, 9));
    w.key(KeyCode::Enter);
    w.has("not started: it takes a larger");
    assert_eq!(w.wants(), None);
    w.size = (80, 24);
    w.key(KeyCode::Up);
    w.key(KeyCode::Enter);
    w.begins();
    // Nor to another folder than the one before them.
    let mut w = Way::about(lacks("no_machine"), (80, 24));
    w.now += AGAIN;
    w.found(lacks("trust"));
    w.quick(KeyCode::Enter);
    w.has("not started: enter again");
}

/// What a start does first has to stand on the screen, or there is no yes.
#[test]
fn nothing_is_done_first_that_is_not_shown() {
    for prepare in [
        json!({"trust": "~/git/other"}),
        json!({"trust": "~/git/shop", "opens": "a port"}),
        json!({"plugin": true}),
        json!({"trust": "~/git/shop", "plugin": true}),
    ] {
        let mut v = lacks("trust");
        v["prepare"] = prepare;
        let w = Way::about(v, (80, 24));
        w.has("! A start would do something that this pooltime can't show you.");
        w.hasnt("start reading");
    }
    let mut v = checked();
    v["prepare"] = json!({"trust": "~/git/shop"});
    Way::about(v, (80, 24)).hasnt("Start reading");
    // What this version knows nothing of is shown all the same, and nothing in it turns the text around.
    let mut v = checked();
    v["missing"] =
        json!([{"what": "x", "stops": false, "says": "It also\u{202e} waters the plants."}]);
    let w = Way::about(v, (80, 24));
    w.has("! It also waters the plants.");
    w.has("Start reading");
}

#[test]
fn it_goes_on_by_itself_once_a_machine_is_there() {
    let mut w = Way::about(lacks("no_machine"), (80, 24));
    w.has("! Runs on no machine for it");
    assert_eq!(w.wants(), None);
    w.now += AGAIN;
    w.found(lacks("no_machine"));
    w.now += AGAIN;
    w.found(checked());
    w.has("❯ 1. Start reading");
    w.now += 10 * AGAIN;
    assert_eq!(w.wants(), None);
}

#[test]
fn a_start_that_fails_says_why_and_can_be_tried_again() {
    let mut w = Way::about(checked(), (80, 24));
    w.key(KeyCode::Enter);
    w.begins();
    w.begun(Err(Some(
        "mini-1 couldn't get example/shop from GitHub.".into(),
    )));
    w.found(checked());
    println!("{}", w.screen());
    w.has("! It didn't start: mini-1 couldn't get example/shop from GitHub.");
    w.has("❯ 1. Try again 2. Another repository…");
    w.key(KeyCode::Enter);
    w.begins();
    // They don't wait for it: it goes on, and the list says what came of it.
    w.key(KeyCode::Esc);
    w.has("shop starting on mini-1");
    w.app.select(&RowId::SetUp);
    w.begun(Err(Some("no".into())));
    w.has("The assistant for shop didn't start: no");
}

#[test]
fn a_start_whose_answer_is_lost_is_found_in_the_lists() {
    let mut w = Way::about(checked(), (80, 24));
    w.key(KeyCode::Enter);
    w.begins();
    w.now += Duration::from_secs(90);
    w.begun(Err(None));
    w.has("This takes longer than usual.");
    assert_eq!(w.wants(), None);
    w.lists(&list(reading()));
    assert_eq!(w.wants(), None);
    assert!(w.app.on_page());

    let mut w = Way::about(checked(), (80, 24));
    w.key(KeyCode::Enter);
    w.begins();
    w.begun(Err(None));
    w.now += LOST_FOR;
    w.found(checked());
    w.has("It didn't start: the fleet server didn't say whether it did.");
}

#[test]
fn what_it_had_before_is_gone_on_with_only_when_they_say_so() {
    let mut v = checked();
    v["before"] = json!({"list": "l0", "open": 4});
    let mut w = Way::about(v.clone(), (80, 24));
    println!("{}", w.screen());
    w.has("shop had an assistant before, with 4 open things on its list.");
    w.has("Starting with an empty list deletes that list.");
    w.has("❯ 1. Go on with that list 2. Start with an empty list");
    w.key(KeyCode::Enter);
    assert_eq!(w.begins()["keep"], json!(true));
    let mut w = Way::about(v, (80, 24));
    w.key(KeyCode::Down);
    w.key(KeyCode::Enter);
    assert_eq!(w.begins()["keep"], json!(false));
}

/// Whatever is missing and however small the window: no start without what it costs, and no two choices
/// that read the same.
#[test]
fn a_start_says_what_it_costs_and_each_choice_what_it_does() {
    let mut all = lacks("trust");
    for what in ["github", "plugin"] {
        let m = lacks(what)["missing"][0].clone();
        all["missing"].as_array_mut().unwrap().push(m);
    }
    all["prepare"]["plugin"] = json!(true);
    all["before"] = json!({"list": "l0", "open": 4});
    let w = Way::about(all.clone(), (80, 24));
    println!("{}", w.screen());
    w.has("2. Trust the folder and go on with that list without GitHub");
    w.has("3. Trust the folder and start with an empty list without GitHub");
    w.has("Starting with an empty list deletes that list.");
    for found in [all, lacks("trust"), lacks("github"), checked()] {
        for height in 4..30 {
            let mut w = Way::about(found.clone(), (80, height));
            let n = if found["missing"].to_string().contains("github") {
                '2'
            } else {
                '1'
            };
            w.key(KeyCode::Char(n));
            let costs = w.screen().contains("It uses your Claude plan");
            w.key(KeyCode::Enter);
            let starts = matches!(w.wants(), Some(Do::Begin { .. }));
            assert!(costs || !starts, "80x{height}\n{}", w.screen());
            assert!(starts || height < 24, "80x{height}\n{}", w.screen());
        }
    }
}

#[test]
fn another_repository_or_machine_is_picked_from_what_there_is() {
    let mut two = checked();
    two["machines"] = json!([
        {"name": "mini-1", "says": "online, has the repository"},
        {"name": "mini-2", "says": "online, gets the repository from GitHub first"}]);
    let mut w = Way::about(two, (80, 24));
    w.key(KeyCode::Char('3'));
    w.key(KeyCode::Enter);
    println!("{}", w.screen());
    w.has("Run the assistant for shop on which machine?");
    w.key(KeyCode::Down);
    w.key(KeyCode::Enter);
    let (n, asked) = w.looks_up();
    assert_eq!(asked, json!(["example/shop", null, "mini-2"]));
    let mut v = checked();
    (v["machine"], v["says"]) = (
        json!("mini-2"),
        json!("online, gets the repository from GitHub first"),
    );
    w.came(Came::Checked { n, got: Ok(v) });
    w.has("Runs on mini-2");
    w.key(KeyCode::Char('2'));
    w.key(KeyCode::Enter);
    println!("{}", w.screen());
    w.has("An assistant for which repository? the ones you worked in, latest first");
    w.has("❯ example/shop");
    w.has("example/blog");
    w.write("blog");
    w.hasnt("example/shop");
    w.key(KeyCode::Enter);
    assert_eq!(w.looks_up().1, json!(["example/blog", null, null]));
    w.has("Set up an assistant for blog");
    // A step back at a time.
    w.key(KeyCode::Esc);
    w.has("An assistant for which repository?");
    w.key(KeyCode::Esc);
    w.app.paste("git@github.com:Example/Other.git", w.now);
    w.has("An assistant for which repository?");
    w.has("❯ example/other");
    w.key(KeyCode::Enter);
    w.has("Set up an assistant for other");
}

#[test]
fn left_goes_back_a_step_at_a_time_to_the_sessions() {
    let mut w = Way::about(checked(), (80, 24));
    w.key(KeyCode::Char('2'));
    w.key(KeyCode::Enter);
    w.has("An assistant for which repository?");
    // In what is typed it moves the cursor.
    w.write("log");
    for _ in 0..4 {
        w.key(KeyCode::Left);
    }
    w.write("b");
    w.has("example/blog");
    w.key(KeyCode::End);
    for _ in 0..4 {
        w.key(KeyCode::Backspace);
    }
    w.key(KeyCode::Left);
    w.has("Set up an assistant for shop");
    w.key(KeyCode::Left);
    assert!(!w.app.on_start() && !w.app.on_page());

    // Also while it is being started.
    let mut w = Way::about(checked(), (80, 24));
    w.key(KeyCode::Enter);
    w.begins();
    w.key(KeyCode::Left);
    assert!(!w.app.on_start());
}

#[test]
fn a_repository_that_has_one_opens_its_page() {
    let mut w = Way::shop((80, 24));
    w.lists(&list(json!({"state": "approved"})));
    w.app.select(&RowId::SetUp);
    w.key(KeyCode::Enter);
    w.write("shop");
    w.has("❯ example/shop");
    w.has("has one");
    w.key(KeyCode::Enter);
    assert!(w.app.on_page() && !w.app.on_start());
}

#[test]
fn the_row_is_hidden_for_good_and_says_how_to_go_on() {
    let mut w = Way::shop((80, 24));
    w.app.select(&RowId::SetUp);
    w.ctrl('x');
    w.has("Hidden. To set up an assistant, run pooltime assistant in the repository.");
    w.hasnt("Assistants");
    assert!(w.app.start.hidden);
    assert!(w.app.selected.as_ref().unwrap().is_session());
    // The command opens it all the same.
    w.app.start.open_first = true;
    w.looks_up();
    w.has("Set up an assistant for shop");
}

#[test]
fn the_command_opens_what_there_is_for_the_folder() {
    let mut w = Way::new(Here::None, (80, 24));
    w.has("+ Set up an assistant you say what you want");
    w.app.start.open_first = true;
    assert_eq!(w.wants(), None);
    w.has("An assistant for which repository?");

    let mut w = Way::shop((80, 24));
    w.lists(&list(reading()));
    w.app.start.open_first = true;
    w.wants();
    assert!(w.app.on_page());

    // With a fleet server that can't say what is missing there is no row, and the command says why.
    let mut w = Way::shop((80, 24));
    let mut old = fleet(work());
    old.server_capabilities = vec!["lists".into()];
    w.app.set_snapshot(old);
    w.hasnt("Assistants");
    w.app.start.open_first = true;
    assert_eq!(w.wants(), None);
    println!("{}", w.screen());
    w.has("! pooltime on your fleet server is too old to set up an assistant.");
    w.has("Update it there: pooltime update");
}

#[test]
fn reading_is_stopped_only_after_a_question() {
    for from_page in [true, false] {
        let mut w = Way::shop((80, 24));
        w.lists(&list(reading()));
        w.app.select(&RowId::session("s-Assistant for shop"));
        if from_page {
            w.key(KeyCode::Enter);
            w.lists(&list(reading()));
        }
        w.ctrl('x');
        println!("{}", w.screen());
        w.has("Stop reading shop?");
        w.has("What it read is dropped, and its row goes.");
        w.has("❯ 1. Keep reading 2. Stop reading");
        w.key(KeyCode::Enter);
        assert_eq!(w.wants(), None);
        assert_eq!(w.app.on_page(), from_page);
        w.ctrl('x');
        w.quick(KeyCode::Down);
        w.quick(KeyCode::Enter);
        w.has("not stopped: enter again");
        w.key(KeyCode::Enter);
        assert_eq!(w.wants(), Some(Do::Stop { list: "l1".into() }));
        let list = "l1".to_owned();
        let got = Err("the fleet server doesn't answer".into());
        w.came(Came::Stopped {
            list: list.clone(),
            got,
        });
        w.has("! Not stopped: the fleet server doesn't answer.");
        w.came(Came::Stopped {
            list,
            got: Ok(true),
        });
        assert!(!w.app.on_page() && !w.app.on_start());
        w.has("Stopped: nothing is left of it.");
        w.hasnt("one page to approve");
        w.has("+ Set up an assistant for shop");
    }
    // One that works isn't asked about like that.
    let mut w = Way::shop((80, 24));
    w.lists(&list(json!({"state": "approved"})));
    w.app.select(&RowId::session("s-Assistant for shop"));
    w.ctrl('x');
    w.has("ctrl+x again to remove");
}

/// The list of shop's assistant that was approved: it is `running`, and has started two sessions.
fn works(running: &str) -> Value {
    let mut l = list(json!({"state": "approved"}));
    l["about"]["running"] = json!(running);
    l["sessions"] = json!(["s-coupon rounding", "s-search index"]);
    l["asks"] = json!({"open": 0, "first": null});
    l
}

/// On the row of shop's assistant.
fn on_its_row(l: &Value, size: (u16, u16)) -> Way {
    let mut w = Way::shop(size);
    w.lists(l);
    w.app.select(&RowId::session("s-Assistant for shop"));
    w
}

#[test]
fn it_is_paused_resumed_and_turned_off_from_one_box() {
    for size in BOTH {
        for from_page in [false, true] {
            let mut w = on_its_row(&works("on"), size);
            w.has("shop 1 session at work");
            w.has("ctrl+x to pause or turn off");
            if from_page {
                w.key(KeyCode::Enter);
                w.lists(&works("on"));
                w.ctrl('x');
                w.has("▸ Pause it or turn it off…");
                w.key(KeyCode::Up);
                w.key(KeyCode::Enter);
            } else {
                w.ctrl('x');
            }
            println!("{}", w.screen());
            w.has("Assistant for shop 1 session at work");
            w.has("❯ Pause It starts, merges and removes nothing until you resume.");
            w.has("finishes what it is doing. What its");
            w.has("Turn off It ends. Its 2 sessions become yours");
            w.has("Set-up See or change what you approved");
            w.has("↑/↓ to choose · enter to select · esc to cancel");
            // Neither the same key once more nor an `enter` that was meant for the list does anything.
            w.ctrl('x');
            w.quick(KeyCode::Enter);
            w.has("not paused: enter again");
            w.quick(KeyCode::Char('2'));
            w.app
                .start_mouse(MouseEventKind::Down(MouseButton::Left), Some(0));
            assert_eq!(w.wants(), None);
            w.key(KeyCode::Enter);
            let does = |to| {
                Some(Do::Turn {
                    list: "l1".into(),
                    to,
                })
            };
            assert_eq!(w.wants(), does(Running::Paused));
            w.has("Pausing it…");
            w.key(KeyCode::Enter);
            assert_eq!(w.wants(), None, "once");
            let came = |to, got| Came::Turned {
                list: "l1".into(),
                to,
                got,
            };
            w.came(came(Running::Paused, Ok(None)));
            assert_eq!((w.app.on_start(), w.app.on_page()), (false, from_page));
            w.has("The assistant for shop is paused.");
            // On the page the first one closes the question that is open there.
            while w.app.on_page() {
                w.key(KeyCode::Esc);
            }
            w.has("‖ shop paused · 1 session finishing");
            w.now += Duration::from_secs(10);
            w.has("ctrl+x to resume or turn off");

            w.ctrl('x');
            println!("{}", w.screen());
            w.has("Assistant for shop paused · 1 session finishing");
            w.has("❯ Resume It goes on where it was");
            w.hasnt("Pause ");
            w.key(KeyCode::Enter);
            assert_eq!(w.wants(), does(Running::On));
            w.came(came(Running::On, Ok(Some("its machine is offline".into()))));
            w.has("The assistant for shop goes on as soon as it can: its machine is offline.");

            w.ctrl('x');
            w.key(KeyCode::Down);
            w.key(KeyCode::Enter);
            assert_eq!(w.wants(), does(Running::Off));
            w.has("Turning it off…");
            w.came(came(Running::Off, Err(Some("the database is busy".into()))));
            w.has("It is not turned off: the database is busy.");
            w.key(KeyCode::Down);
            w.key(KeyCode::Enter);
            assert_eq!(w.wants(), does(Running::Off));
            // The lists say so before its machine did it: the box stays until that answer.
            w.lists(&works("off"));
            w.has("Turn off It ends. Its 2 sessions become yours");
            w.has("Turning it off…");
            w.came(came(Running::Off, Ok(None)));
            println!("{}", w.screen());
            w.has("Assistants ❯ + Set up an assistant for shop again its list is kept");
            w.has("The assistant for shop is off. Its 2 sessions are yours now.");
            w.has("Assistant for shop turned off mini-1");
        }
    }
}

#[test]
fn the_third_choice_leads_to_what_was_approved() {
    for from_page in [false, true] {
        let mut w = on_its_row(&works("on"), (80, 24));
        if from_page {
            w.key(KeyCode::Enter);
            w.lists(&works("on"));
        }
        w.ctrl('x');
        w.key(KeyCode::Down);
        w.key(KeyCode::Down);
        w.key(KeyCode::Enter);
        assert_eq!(w.wants(), None);
        assert!(w.app.on_page() && !w.app.on_start());
        w.lists(&works("on"));
        w.has("What it may decide by itself ──");
    }
}

/// The choices are to what stood there: one that is changed from elsewhere meanwhile isn't changed back.
#[test]
fn the_box_follows_what_happens_elsewhere() {
    let mut w = on_its_row(&works("on"), (80, 24));
    w.ctrl('x');
    w.key(KeyCode::Up);
    w.now += Duration::from_secs(5);
    w.lists(&works("paused"));
    w.has("❯ Resume");
    w.quick(KeyCode::Enter);
    assert_eq!(w.wants(), None);
    w.has("not resumed: enter again");
    w.lists(&works("off"));
    assert!(!w.app.on_start());
}

#[test]
fn an_answer_that_is_lost_is_not_said_to_be_a_no() {
    let mut w = on_its_row(&works("on"), (80, 24));
    w.ctrl('x');
    w.key(KeyCode::Enter);
    w.wants();
    let (list, to) = ("l1".into(), Running::Paused);
    w.came(Came::Turned {
        list,
        to,
        got: Err(None),
    });
    w.has("No answer from the fleet server.");
    w.hasnt("not paused");
    // It was done all the same, and the lists said so before the answer was given up.
    for (is, says) in [
        ("paused", "❯ Resume"),
        ("off", "No answer from the fleet server."),
    ] {
        let mut w = on_its_row(&works("on"), (80, 24));
        w.ctrl('x');
        w.key(KeyCode::Enter);
        w.wants();
        w.lists(&works(is));
        w.has("Pausing it…");
        let (list, to) = ("l1".into(), Running::Paused);
        let got = Err(None);
        w.came(Came::Turned { list, to, got });
        w.has(says);
        assert_eq!(w.app.on_start(), is == "paused");
    }
}

/// Off is for good: with no room for what it does it isn't turned off. Pausing goes all the same.
#[test]
fn the_box_fits_every_window() {
    for width in [20, 39, 50, 64, 80, 100, 160] {
        for height in [3, 6, 10, 16, 24, 50] {
            let mut w = on_its_row(&works("on"), (width, height));
            w.ctrl('x');
            for _ in 0..3 {
                let s = w.screen();
                assert!(s.contains('❯'), "{width}x{height}\n{s}");
                w.key(KeyCode::Down);
            }
        }
    }
    let mut w = on_its_row(&works("on"), (40, 8));
    w.ctrl('x');
    w.key(KeyCode::Down);
    w.key(KeyCode::Enter);
    assert_eq!(w.wants(), None);
    w.key(KeyCode::Up);
    w.key(KeyCode::Enter);
    assert!(matches!(w.wants(), Some(Do::Turn { .. })));
}

/// One that waits stays above the others: moving the other over it would change nothing that is seen.
#[test]
fn one_that_waits_is_not_moved_over_and_says_why() {
    let mut w = Way::shop((100, 24));
    let mut blog = works("on");
    blog["id"] = json!("l2");
    blog["project"] = json!("example/blog");
    blog["about"] = json!({"title": "blog", "assistant": "s-search index", "running": "on"});
    let mut asks = works("on");
    asks["asks"] = json!({"open": 1, "first": "What now?"});
    let mut all = work();
    all.push(session("Assistant for shop", "example/shop", "working", 2));
    w.app.set_snapshot(fleet(all));
    let lists = |w: &mut Way, shop: &Value| {
        let all = heads(&json!({"lists": [shop, blog]}));
        w.app.lists_came(Ok(all), w.now);
        w.screen();
    };
    let moves = |w: &mut Way, id: &str, code| {
        w.app.select(&RowId::session(id));
        w.press(KeyEvent::new(code, KeyModifiers::SHIFT))
    };
    lists(&mut w, &asks);
    for (id, code) in [
        ("s-Assistant for shop", KeyCode::Down),
        ("s-search index", KeyCode::Up),
    ] {
        assert_eq!(moves(&mut w, id, code), Action::None);
        w.has("not moved: shop waits for you, and stays above the others until then");
        w.app.status = None;
    }
    lists(&mut w, &works("on"));
    let ids = w.app.session_ids();
    let code = match ids[0] == "s-search index" {
        true => KeyCode::Down,
        false => KeyCode::Up,
    };
    let moved = moves(&mut w, "s-search index", code);
    assert!(matches!(moved, Action::Reorder(_)), "{moved:?}");
}

#[test]
fn what_goes_wrong_later_stands_in_its_row() {
    let mut w = on_its_row(&works("on"), (120, 30));
    let mut asks = works("on");
    asks["asks"] = json!({"open": 1, "first": "Coupon: the tests fail after 3 tries. What now?"});
    w.lists(&asks);
    w.has("✻ shop 1 question · Coupon: the tests fail after 3 tries. What now?");
    w.has("2 awaiting input");
    // All of it in the colour of what needs them, as a flag's.
    for what in ["✻ shop", "1 question · Coupon"] {
        assert_eq!(w.colour(what), Some(AMBER), "{what}");
    }
    asks["asks"] = json!({"open": 5, "changes": 1, "first": "May I close #188?"});
    w.lists(&asks);
    w.has("✻ shop 5 questions · 1 change to approve · May I close #188?");
    // The age is that of what waits.
    asks["asks"]["since"] = json!(NOW - 14 * MINUTE);
    w.lists(&asks);
    w.has("May I close #188? mini-1 14m");
    asks["asks"] = json!({"open": 0, "changes": 2, "first": "Merging: “don't ask”"});
    w.lists(&asks);
    w.has("✻ shop 2 changes to approve · Merging: “don't ask”");
    w.has("2 awaiting input");
    // The same number as on its page: a step of theirs is a question.
    asks["asks"] = json!({"open": 1, "steps": 1, "announced": 1, "close": 3,
        "first": "May I close #188?"});
    w.lists(&asks);
    w.has("✻ shop 2 questions · 1 that can't be undone · 3 to close · May I close #188?");
    // What only wants their yes is said, but nothing waits for it.
    asks["asks"] = json!({"open": 0, "close": 3, "first": "Postcode check"});
    w.lists(&asks);
    w.has(" shop 3 to close");
    w.has("1 awaiting input");
    // All answered: as before, with the view open all through.
    w.lists(&works("on"));
    w.hasnt("to approve");
    w.has("1 awaiting input");
    asks["asks"] = json!({"open": 1, "first": "Coupon: the tests fail after 3 tries. What now?"});
    w.lists(&asks);
    // What they can do something about comes first.
    let until = Some("14:20".to_owned());
    w.app.pool = Some(super::super::pool::Pool {
        runway: super::super::pool::Runway::Out { until },
        ..Default::default()
    });
    w.has("1 question · Coupon");
    let mut paused = asks.clone();
    paused["about"]["running"] = json!("paused");
    w.lists(&paused);
    w.has("‖ shop paused · 1 question · Coupon: the tests fail");
    w.has("1 awaiting input");
    w.lists(&works("on"));
    w.has("✻ shop waits: your Claude plan is used up until 14:20");
    w.app.pool = None;
    w.lists(&list(
        json!({"state": "failed", "why": "its session did not start"}),
    ));
    w.has("• shop stopped reading: its session did not start · enter to try again");
    w.has("enter to try again · ctrl+x to stop it · ? for shortcuts");
    // Its session is over: what its own sessions do doesn't hide that.
    w.lists(&works("on"));
    let was = w.app.snap.clone();
    let mut snap = was.clone();
    let its = snap.sessions.iter_mut();
    its.filter(|s| s.info.name == "Assistant for shop")
        .for_each(|s| s.info.state = SessionState::Failed);
    w.app.set_snapshot(snap.clone());
    w.hasnt("session at work");
    // But not what waits for them.
    let came = |w: &mut Way, l: &Value| {
        (w.app).lists_came(Ok(heads(&json!({ "lists": [l] }))), w.now);
    };
    came(&mut w, &asks);
    w.has("✻ shop failed · 1 question · Coupon");
    // A flag of its own says what it is.
    let its = snap.sessions.iter_mut();
    its.filter(|s| s.info.name == "Assistant for shop")
        .for_each(|s| {
            s.info.state = SessionState::Done;
            s.info.needs_you = Some(NeedsYou {
                what: "plug the phone in".into(),
                ..NeedsYou::default()
            });
        });
    w.app.set_snapshot(snap);
    w.has("✻ shop 1 question · needs you: plug the phone in");
    came(&mut w, &works("on"));
    w.has("✻ shop needs you: plug the phone in");
    assert_eq!(w.colour("needs you: plug"), Some(AMBER));
    asks["asks"]["open"] = json!(2);
    w.app.set_snapshot(was);
    // Its machine goes.
    w.lists(&works("on"));
    let mut snap = w.app.snap.clone();
    snap.machines[0].online = false;
    snap.sessions
        .iter_mut()
        .for_each(|s| s.offline_since = Some(NOW - MINUTE));
    w.app.set_snapshot(snap.clone());
    w.has("! shop mini-1 is offline. Waits for it");
    w.has("0 awaiting input");
    came(&mut w, &asks);
    w.has("! shop mini-1 is offline. 2 questions · Coupon");
    w.has("1 awaiting input");
    // Its row can't say that its page is ready, so that isn't counted.
    came(&mut w, &list(json!({"state": "ready"})));
    w.has("0 awaiting input");
    let group = GroupKey::State(super::super::model::Group::Assistants);
    w.app.select(&RowId::Header(group.clone()));
    w.key(KeyCode::Enter);
    w.has("Assistants 1");
    w.hasnt("1 waiting");
    w.key(KeyCode::Enter);
    w.app
        .lists_came(Ok(heads(&json!({"lists": [works("paused")]}))), w.now);
    w.has("‖ shop paused · mini-1 is offline");
}

#[test]
fn how_it_goes_stands_in_its_row() {
    let mut w = Way::shop((80, 24));
    for (setup, says) in [
        (
            json!({"state": "reading", "why": "mini-1 is offline"}),
            "waits: mini-1 is offline",
        ),
        (
            json!({"state": "failed", "why": "it took longer than 15 minutes"}),
            "stopped reading: it took longer",
        ),
    ] {
        w.lists(&list(setup));
        w.has(says);
    }
    // Folded, the way to another goes with them.
    w.app.select(&RowId::Header(GroupKey::State(
        super::super::model::Group::Assistants,
    )));
    w.key(KeyCode::Enter);
    w.has("Assistants 1");
    w.hasnt("Set up another");
    w.hasnt("1 waiting");
    let mut asks = works("on");
    asks["asks"] = json!({"open": 5, "changes": 1, "first": "May I close the coupon issue?"});
    w.lists(&asks);
    w.has("Assistants 1 · 1 waiting");
    w.key(KeyCode::Enter);
    // With little room more is left of the question.
    w.has("✻ shop 5 questions · 1 change · May I close the");
}

#[test]
fn a_start_on_its_way_is_not_offered_again_and_two_are_told_apart() {
    let mut w = Way::about(checked(), (80, 24));
    w.key(KeyCode::Enter);
    w.begins();
    w.key(KeyCode::Esc);
    w.app.select(&RowId::SetUp);
    w.key(KeyCode::Enter);
    w.has("Starting on mini-1");
    w.hasnt("1. ");
    w.key(KeyCode::Enter);
    assert_eq!(w.wants(), None);
    // Another goes its own way meanwhile.
    w.key(KeyCode::Esc);
    let blog = Here::Repo("example/blog".into());
    w.app.start.screen = Some(w.app.about(blog, w.now));
    let mut v = checked();
    v["project"] = json!("example/blog");
    w.found(v);
    w.key(KeyCode::Enter);
    w.begins();
    w.begun(Err(Some("its folder is gone".into())));
    w.has("Starting on mini-1");
    w.key(KeyCode::Esc);
    w.has("The assistant for shop didn't start: its folder is gone");
    w.app.start.begun.clear();
    w.now += Duration::from_secs(60);
    w.has("+ Set up an assistant for shop it didn't start: enter says why");
    w.app.select(&RowId::SetUp);
    w.key(KeyCode::Enter);
    w.found(checked());
    w.has("! It didn't start: its folder is gone.");
    w.has("1. Try again");
}

#[test]
fn an_answer_about_the_machine_before_counts_no_more() {
    let mut two = checked();
    two["machines"] = json!([{"name": "mini-1", "says": ""}, {"name": "mini-2", "says": ""}]);
    let mut w = Way::about(two.clone(), (80, 24));
    // A look is on its way when they choose.
    w.app.start.screen.as_mut().unwrap().looked = None;
    let (late, _) = w.looks_up();
    w.key(KeyCode::Char('3'));
    w.key(KeyCode::Enter);
    w.key(KeyCode::Down);
    w.key(KeyCode::Enter);
    w.came(Came::Checked {
        n: late,
        got: Ok(two.clone()),
    });
    w.has("Runs on looking…");
    let (n, asked) = w.looks_up();
    assert_eq!(asked[2], "mini-2");
    // It can't after all: that is said, and the one that can stands there.
    w.came(Came::Checked { n, got: Ok(two) });
    w.has("Runs on mini-1");
    w.has("mini-2 can't run it now");
}

#[test]
fn the_cursor_stays_on_its_repository() {
    let mut w = Way::new(Here::None, (80, 24));
    w.app.select(&RowId::SetUp);
    w.key(KeyCode::Enter);
    w.key(KeyCode::Down);
    w.has("❯ example/blog");
    let mut all = work();
    all.push(session("new", "example/aaa", "working", 0));
    w.app.set_snapshot(fleet(all));
    w.has("example/aaa");
    w.has("❯ example/blog");
    // Nor does it move while another screen is over it.
    w.key(KeyCode::Enter);
    let mut all = work();
    all.push(session("new", "example/aaa", "working", 0));
    all.push(session("newer", "example/zzz", "working", 0));
    w.app.set_snapshot(fleet(all));
    w.key(KeyCode::Esc);
    w.has("example/zzz");
    w.has("❯ example/blog");
}

#[test]
fn a_list_that_was_never_set_up_is_not_asked_about() {
    let mut w = Way::shop((80, 24));
    let mut l = list(reading());
    l.as_object_mut().unwrap().remove("setup");
    w.lists(&l);
    w.app.select(&RowId::session("s-Assistant for shop"));
    w.ctrl('x');
    w.hasnt("Stop reading");
    w.has("ctrl+x again to remove");
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let who = ["-c", "user.name=x", "-c", "user.email=x@example.com"];
    let out = crate::fleet::git::command()
        .arg("-C")
        .arg(dir)
        .args(who)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn a_repository_that_is_only_here_is_told_from_one_elsewhere() {
    use crate::fleet::claude::pr_status::tests::fake_gh;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("shop");
    std::fs::create_dir(&dir).unwrap();
    assert_eq!(here(&dir), Here::None);
    git(&dir, &["init", "-q"]);
    let only = |commits, login: Option<&str>| Here::Only {
        dir: dir.clone(),
        name: "shop".into(),
        commits,
        login: login.map(str::to_owned),
    };
    let signed_in = fake_gh(tmp.path(), "echo example");
    assert_eq!(
        io::look(&dir, None, &signed_in),
        only(false, Some("example"))
    );
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let signed_out = fake_gh(tmp.path(), "echo 'run gh auth login' >&2; exit 4");
    assert_eq!(io::look(&dir, None, &signed_out), only(true, None));
    assert_eq!(
        io::look(&dir, None, &tmp.path().join("none")),
        only(true, None)
    );

    // Made only private, and said when it wasn't.
    let asked = tmp.path().join("asked");
    let body = format!("echo \"$@\" > '{}'", asked.display());
    io::publish(&dir, "example/shop", &fake_gh(tmp.path(), &body)).unwrap();
    let asked = std::fs::read_to_string(asked).unwrap();
    assert!(
        asked.starts_with("repo create example/shop --private --source "),
        "{asked}"
    );
    let taken = fake_gh(
        tmp.path(),
        "echo 'Name already exists on this account' >&2; exit 1",
    );
    let why = io::publish(&dir, "example/shop", &taken).unwrap_err();
    assert_eq!(why, "Name already exists on this account");

    // Whatever its remote is called.
    git(
        &dir,
        &["remote", "add", "work", "https://git.example.com/x.git"],
    );
    assert!(matches!(here(&dir), Here::Elsewhere { .. }));
    git(
        &dir,
        &[
            "remote",
            "add",
            "origin",
            "https://me:pw@git.example.com/shop.git",
        ],
    );
    let host = "git.example.com".to_owned();
    let name = "shop".to_owned();
    assert_eq!(
        here(&dir),
        Here::Elsewhere {
            dir: dir.clone(),
            name,
            host
        }
    );
    git(
        &dir,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:Example/Shop.git",
        ],
    );
    let repo = "example/shop".to_owned();
    // One that was just made, and that the push didn't reach.
    let none = tmp.path().join("none");
    let unpushed = Here::Unpushed {
        dir: dir.clone(),
        repo: repo.clone(),
    };
    assert_eq!(io::look(&dir, None, &none), unpushed);
    assert_eq!(here(&dir), unpushed);
    // A bare clone with worktrees never has such a record.
    git(&dir, &["config", "--unset-all", "remote.origin.fetch"]);
    assert_eq!(here(&dir), Here::Repo(repo.clone()));
    git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert_eq!(io::look(&dir, None, &none), Here::Repo(repo));
}

#[test]
fn one_that_is_only_on_this_mac_gets_a_place_only_by_their_press() {
    let dir = std::path::PathBuf::from("/x/shop");
    let only = |commits, login: Option<&str>| Here::Only {
        dir: dir.clone(),
        name: "shop".into(),
        commits,
        login: login.map(str::to_owned),
    };
    for size in BOTH {
        let mut w = Way::new(only(true, None), size);
        w.app.select(&RowId::SetUp);
        w.key(KeyCode::Enter);
        let Some(Do::Look { n, .. }) = w.wants() else {
            panic!("not looked at");
        };
        let got = only(true, Some("example"));
        w.came(Came::Looked { n, got });
        println!("{}", w.screen());
        w.has("! shop is only on this Mac.");
        w.has("❯ 1. Make a private repository on GitHub: example/shop");
        w.has("2. I'll add one myself");
        w.quick(KeyCode::Enter);
        w.has("nothing was made: enter again");
        w.key(KeyCode::Enter);
        let (dir, repo) = (dir.clone(), "example/shop".to_owned());
        let want = Do::Publish {
            dir: dir.clone(),
            repo,
        };
        assert_eq!(w.wants(), Some(want));
        // It goes on without them, and isn't offered again.
        w.key(KeyCode::Esc);
        w.has("its repository is being made on GitHub");
        w.app.select(&RowId::SetUp);
        w.key(KeyCode::Enter);
        w.has("Making it on GitHub");
        w.key(KeyCode::Enter);
        assert_eq!(w.wants(), None);
        w.came(Came::Published { dir, why: None });
        let Some(Do::Look { n, .. }) = w.wants() else {
            panic!("not looked at");
        };
        let got = Here::Repo("example/shop".into());
        w.came(Came::Looked { n, got });
        w.found(checked());
        w.has("❯ 1. Start reading");
    }
    for (here, says) in [
        (only(false, Some("example")), "It has no commit yet"),
        (
            only(true, None),
            "On this Mac: gh auth login, then look again.",
        ),
    ] {
        let mut w = Way::new(here.clone(), (80, 24));
        w.app.select(&RowId::SetUp);
        w.key(KeyCode::Enter);
        if let Some(Do::Look { n, .. }) = w.wants() {
            w.came(Came::Looked { n, got: here });
        }
        println!("{}", w.screen());
        w.has(says);
        w.has("❯ 1. Look again 2. Another repository…");
    }
    // Made, but nothing came there: that is no repository to start with.
    let mut w = Way::new(only(true, Some("example")), (80, 24));
    w.app.select(&RowId::SetUp);
    w.key(KeyCode::Enter);
    let Some(Do::Look { n, .. }) = w.wants() else {
        panic!("not looked at");
    };
    let got = Here::Unpushed {
        dir: dir.clone(),
        repo: "example/shop".into(),
    };
    w.came(Came::Looked { n, got });
    println!("{}", w.screen());
    w.has("! example/shop is on GitHub, but nothing was pushed there from here.");
    w.has("In this folder: git push -u origin HEAD");
    w.hasnt("Start reading");
    // It goes on by itself once that was done.
    w.now += AGAIN;
    assert!(matches!(w.wants(), Some(Do::Look { .. })));
    let (name, host) = ("shop".to_owned(), "git.example.com".to_owned());
    let mut w = Way::new(Here::Elsewhere { dir, name, host }, (80, 24));
    w.app.select(&RowId::SetUp);
    w.key(KeyCode::Enter);
    println!("{}", w.screen());
    w.has("! Repository shop at git.example.com, not on GitHub");
    w.has("An assistant for shop isn't possible yet.");
    w.has("❯ 1. Another repository…");
}

#[test]
fn it_fits_every_window() {
    for what in ["", "no_machine", "github", "trust", "plugin"] {
        let found = if what.is_empty() {
            checked()
        } else {
            lacks(what)
        };
        let mut w = Way::about(found, (80, 24));
        for width in [20, 39, 50, 64, 80, 100, 160] {
            for height in [3, 6, 10, 16, 24, 30, 50] {
                w.size = (width, height);
                let s = w.screen();
                assert!(s.lines().count() <= usize::from(height));
                // The choice under the cursor is always there.
                assert!(s.contains("❯"), "{what} {width}x{height}\n{s}");
            }
        }
    }
}

#[test]
#[ignore = "writes pictures: see above"]
fn shots() {
    let Ok(folder) = std::env::var("START_SHOTS") else {
        return;
    };
    let folder = std::path::PathBuf::from(folder);
    std::fs::create_dir_all(&folder).unwrap();
    for (size, tag) in [((120, 30), ""), ((80, 24), "-80x24")] {
        let take = |name: &str, w: &Way| {
            let html = screen_html(&w.app, w.now, NOW, w.size);
            std::fs::write(folder.join(format!("{name}{tag}.html")), html).unwrap();
        };
        let mut w = Way::shop(size);
        w.app.select(&RowId::SetUp);
        take("1-find-it", &w);
        w.ctrl('x');
        take("1-hidden", &w);
        take("2-start", &Way::about(checked(), size));
        let mut w = Way::about(checked(), size);
        w.key(KeyCode::Enter);
        w.begins();
        take("2-starting", &w);
        w.begun(Ok("l1".into()));
        let mut l = reading();
        l["looked"] = json!({"at": NOW, "github": true, "issues": 12, "pulls": 3, "sessions": 3});
        w.lists(&list(l));
        take("3-reading", &w);
        w.ctrl('x');
        take("3-stop", &w);
        w.key(KeyCode::Enter);
        w.key(KeyCode::Esc);
        take("3-row-reading", &w);
        w.lists(&list(
            json!({"state": "ready", "started_at": NOW, "page": {}}),
        ));
        take("3-row-ready", &w);
        for what in ["no_machine", "address", "github", "trust", "plugin"] {
            take(&format!("8-{what}"), &Way::about(lacks(what), size));
        }
        let only = Here::Only {
            dir: "/x/shop".into(),
            name: "shop".into(),
            commits: true,
            login: Some("example".into()),
        };
        let mut w = Way::new(only, size);
        w.app.select(&RowId::SetUp);
        w.key(KeyCode::Enter);
        take("8-only-here", &w);
        let mut w = Way::shop(size);
        w.lists(&list(json!({"state": "approved"})));
        w.app.select(&RowId::SetUp);
        take("11-row", &w);
        w.key(KeyCode::Enter);
        take("11-another-one", &w);
        let mut w = on_its_row(&works("on"), size);
        take("10-row-on", &w);
        w.ctrl('x');
        take("10-box-on", &w);
        w.lists(&works("paused"));
        take("10-box-paused", &w);
        w.key(KeyCode::Esc);
        take("10-row-paused", &w);
        w.lists(&works("on"));
        w.key(KeyCode::Enter);
        w.lists(&works("on"));
        take("10-page", &w);
        w.key(KeyCode::Esc);
        w.ctrl('x');
        w.key(KeyCode::Down);
        w.key(KeyCode::Enter);
        w.wants();
        let (of, to, got) = ("l1".into(), Running::Off, Ok(None));
        w.came(Came::Turned { list: of, to, got });
        // Its session ends with it.
        let mut snap = w.app.snap.clone();
        let its = snap.sessions.iter_mut();
        its.filter(|s| s.info.name == "Assistant for shop")
            .for_each(|s| s.info.state = SessionState::Done);
        w.app.set_snapshot(snap);
        take("10-off", &w);
        let mut w = on_its_row(&works("on"), size);
        let mut asks = works("on");
        let first = "Coupon: the tests fail after 3 tries. What now?";
        asks["asks"] = json!({"open": 1, "first": first});
        w.lists(&asks);
        take("9-asks", &w);
        w.lists(&works("on"));
        let until = Some("14:20".to_owned());
        let runway = super::super::pool::Runway::Out { until };
        w.app.pool = Some(super::super::pool::Pool {
            accounts: 1,
            states: vec![("limited", 1)],
            runway,
            ..Default::default()
        });
        take("9-plan", &w);
        w.app.pool = None;
        w.lists(&list(
            json!({"state": "failed", "why": "its session did not start"}),
        ));
        take("9-failed", &w);
        w.lists(&works("on"));
        let mut snap = w.app.snap.clone();
        snap.machines[0].online = false;
        let all = snap.sessions.iter_mut();
        all.for_each(|s| s.offline_since = Some(NOW - 12 * MINUTE));
        w.app.set_snapshot(snap);
        take("9-offline", &w);
    }
}
