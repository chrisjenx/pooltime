//! The line at the bottom of a project's page: new work in that project and profile.

use super::*;

use crate::fleet::proto::{capability, server_capability, Repo};
use crate::fleet::view::app::Started;

const PLACEHOLDER: &str = "❯ / to start new work in acme/shop-app";

/// `a` with machines that have acme/shop-app and acme/till and take profiles.
fn fleet(mut a: App) -> App {
    let mut snap = a.snap.clone();
    snap.server_capabilities
        .push(server_capability::PROFILES.into());
    for m in &mut snap.machines {
        m.capabilities
            .extend(["dispatch".into(), capability::PROFILES.into()]);
        m.repos = ["shop-app", "till"]
            .map(|r| Repo {
                name: r.into(),
                path: format!("/src/{r}"),
                project: Some(format!("acme/{r}")),
            })
            .into();
    }
    a.set_snapshot(snap);
    a
}

fn on_page() -> App {
    fleet(paged(home(vec![ask(1, "one", "A?"), ask(2, "two", "B?")])))
}

fn on_line(a: &mut App, text: &str) {
    ch(a, '/');
    type_text(a, text);
}

/// What `enter` starts: (repo, folder in it, prompt, machine, profile) and its own id.
#[allow(clippy::type_complexity)]
fn starts(
    act: Action,
) -> (
    (
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
    ),
    String,
) {
    let Action::Dispatch {
        repo,
        subdir,
        prompt,
        machine,
        profile,
        client_ref,
        attach,
        ..
    } = act
    else {
        panic!("{act:?}");
    };
    assert!(!attach);
    ((repo, subdir, prompt, machine, profile), client_ref)
}

fn here(
    prompt: &str,
    machine: Option<&str>,
) -> (
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
) {
    (
        SHOP.into(),
        None,
        prompt.into(),
        machine.map(str::to_owned),
        Some("default".into()),
    )
}

#[test]
fn the_line_starts_work_in_this_project_and_profile_only() {
    let mut a = on_page();
    let lines = lines_of(&a, 80, 24);
    assert_eq!(row_with(&lines, PLACEHOLDER), 21, "{lines:#?}");
    on_line(&mut a, "x 1 ? add gift cards");
    assert_eq!(
        footer(&a),
        "enter start a new session in acme/shop-app, on any machine · ctrl+o machine · esc back · ctrl+c clear"
    );
    row_with(&lines_of(&a, 120, 40), "❯ x 1 ? add gift cards");
    let (what, _) = starts(press(&mut a, KeyCode::Enter));
    assert_eq!(what, here("x 1 ? add gift cards", None));
    assert!(!a.assistant.writing());
    row_with(&lines_of(&a, 120, 40), PLACEHOLDER);

    // Another project, no project and a repo to clone are only words here.
    for text in [
        "as in @till and @acme/till",
        "@home sweet home",
        "read @github.com/acme/other first",
    ] {
        let mut a = on_page();
        on_line(&mut a, text);
        assert_eq!(starts(press(&mut a, KeyCode::Enter)).0, here(text, None));
    }
    // A machine is where it goes, and is taken out; every other character stays.
    let mut a = on_page();
    ch(&mut a, '/');
    a.paste(
        "one:\r\n\n  - two  @mini-1\n  - @laptop three",
        Instant::now(),
    );
    assert!(
        footer(&a).contains("in acme/shop-app, on mini-1 · "),
        "{}",
        footer(&a)
    );
    assert_eq!(
        starts(press(&mut a, KeyCode::Enter)).0,
        here("one:\n\n  - two\n  - @laptop three", Some("mini-1"))
    );
    // As chosen with ctrl+o.
    let mut a = on_page();
    a.place = Some("mini-1".into());
    on_line(&mut a, "tidy up");
    assert_eq!(
        starts(press(&mut a, KeyCode::Enter)).0,
        here("tidy up", Some("mini-1"))
    );
    // The picker, from the line: what is typed stays, and is typed on after it.
    let mut a = on_page();
    on_line(&mut a, "tidy");
    let k = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    a.handle_key(k, Instant::now());
    assert!(
        footer(&a).starts_with("new sessions: ↑/↓ to choose"),
        "{}",
        footer(&a)
    );
    press(&mut a, KeyCode::Up);
    press(&mut a, KeyCode::Enter);
    type_text(&mut a, " up");
    assert_eq!(
        starts(press(&mut a, KeyCode::Enter)).0,
        here("tidy up", Some("mini-1"))
    );
    // Nothing starts of nothing.
    let mut a = on_page();
    on_line(&mut a, " @mini-1 ");
    assert_eq!(press(&mut a, KeyCode::Enter), Action::None);
    assert!(footer(&a).contains("describe the task first"));
    assert!(a.assistant.writing());
}

#[test]
fn the_line_starts_nothing_in_another_profile() {
    // The profile of the page, whatever the list shows.
    let mut a = on_page();
    let mut snap = a.snap.clone();
    snap.server_capabilities
        .retain(|c| c != server_capability::PROFILES);
    a.set_snapshot(snap);
    on_line(&mut a, "add gift cards");
    assert_eq!(press(&mut a, KeyCode::Enter), Action::None);
    assert!(
        footer(&a).contains("can't start a session in profile"),
        "{}",
        footer(&a)
    );
    row_with(&lines_of(&a, 120, 40), "❯ add gift cards");
    // A machine that serves other profiles only.
    let mut a = on_page();
    let mut snap = a.snap.clone();
    snap.machines[1].profiles =
        serde_json::from_value(json!([{"id": "work", "label": "Work"}])).unwrap();
    a.set_snapshot(snap);
    on_line(&mut a, "add gift cards @mini-1");
    assert_eq!(press(&mut a, KeyCode::Enter), Action::None);
    assert!(
        footer(&a).contains("mini-1 doesn't serve profile"),
        "{}",
        footer(&a)
    );
    row_with(&lines_of(&a, 120, 40), "❯ add gift cards @mini-1");
}

#[test]
fn no_line_where_it_could_do_nothing() {
    let a = fleet(home(vec![ask(1, "one", "A?")]));
    let text = screen(&a, 120, 40);
    assert!(
        !text.contains("❯ /") && !text.contains("new work"),
        "{text}"
    );
    let mut a = fleet(paged(home(vec![item(1, "s-1", "", "loose", "held", "A?")])));
    let text = screen(&a, 120, 40);
    assert!(
        !text.contains("❯ /") && !text.contains("new work"),
        "{text}"
    );
    ch(&mut a, '/');
    assert!(!a.assistant.writing());
    assert!(
        footer(&a).contains("no project to start work in"),
        "{}",
        footer(&a)
    );
}

#[test]
fn words_on_the_line_stay_with_their_project() {
    let mut v = ask(2, "two", "B?");
    v["project"] = json!("acme/till");
    let mut a = fleet(paged(home(vec![ask(1, "one", "A?"), v])));
    on_line(&mut a, "add gift cards");
    press(&mut a, KeyCode::Esc);
    assert!(a.assistant.on_page() && !a.assistant.writing());
    row_with(&lines_of(&a, 120, 40), "❯ / add gift cards");
    // A card shows it too, and its keys are the card's.
    press(&mut a, KeyCode::Right);
    row_with(&lines_of(&a, 80, 24), "❯ / add gift cards");
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Left);
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), "❯ / to start new work in acme/till");
    press(&mut a, KeyCode::Left);
    // Out of the mode, and the assistant off and on again.
    ctrl_n(&mut a);
    a.assistant.reset();
    load(
        &mut a,
        overview(vec![ask(1, "one", "A?")], vec![], vec![]),
        vec![],
    );
    ctrl_n(&mut a);
    press(&mut a, KeyCode::Enter);
    row_with(&lines_of(&a, 120, 40), "❯ / add gift cards");
    assert!(a
        .assistant_unsent()
        .iter()
        .any(|l| l.contains("add gift cards")));
    ch(&mut a, '/');
    type_text(&mut a, "!");
    row_with(&lines_of(&a, 120, 40), "❯ add gift cards!");
    a.handle_key(
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        Instant::now(),
    );
    row_with(&lines_of(&a, 120, 40), PLACEHOLDER);
    assert!(!a.assistant.writing());
}

#[test]
fn a_start_that_failed_puts_its_words_back_on_its_line() {
    let mut a = on_page();
    on_line(&mut a, "add gift cards");
    let (_, id) = starts(press(&mut a, KeyCode::Enter));
    on_line(&mut a, "and a wish list");
    a.start_failed(&id, Instant::now());
    let lines = lines_of(&a, 120, 40);
    let at = row_with(&lines, "❯ add gift cards");
    assert_eq!(lines[at + 1].trim(), "and a wish list");
    assert!(a.input.is_empty(), "never in the list's box");
}

/// A second `enter` never sends the answer under the cursor.
#[test]
fn a_double_enter_on_the_line_only_starts() {
    let mut a = fleet(paged(home(vec![taste(1, "one", "The red kettle")])));
    let t = Instant::now() + Duration::from_secs(30);
    key_at(&mut a, KeyCode::Char('1'), t);
    let kept = a.assistant.reply_text();
    assert!(!kept.is_empty());
    key_at(&mut a, KeyCode::Char('/'), t);
    key_at(&mut a, KeyCode::Char('x'), t);
    starts(key_at(&mut a, KeyCode::Enter, t));
    let soon = t + Duration::from_millis(200);
    assert_eq!(key_at(&mut a, KeyCode::Enter, soon), Action::None);
    assert_eq!(a.assistant.reply_text(), kept, "still here, not held");
    key_at(&mut a, KeyCode::Enter, t + Duration::from_secs(4));
    assert!(a.assistant.confirming(), "as it always asks");
    ch(&mut a, 'y');
    assert_eq!(held_out(&mut a), [answer(1, &kept)]);
}

#[test]
fn what_the_line_started_says_where_it_is() {
    let mut a = on_page();
    on_line(&mut a, "add gift cards");
    let (_, id) = starts(press(&mut a, KeyCode::Enter));
    let new = Started {
        machine: "b".into(),
        job_id: "j9".into(),
        session_id: Some("s-new".into()),
        attach: false,
        row: Some(done_session("s-new", vec![], None)),
    };
    a.started(&id, Some(new), Instant::now());
    let said = "started in acme/shop-app, on b · under Working";
    assert_eq!(footer(&a), said);
    // `o` still opens the decision's own session.
    assert_eq!(ch(&mut a, 'o'), Action::None);
    assert!(!footer(&a).contains("started in"));
}

#[test]
fn with_several_profiles_on_screen_the_line_names_its_own() {
    let mut a = on_page();
    let mut snap = a.snap.clone();
    for m in &mut snap.machines {
        m.profiles = serde_json::from_value(json!([
            {"id": "default", "label": "Personal"}, {"id": "work", "label": "Work"}
        ]))
        .unwrap();
    }
    a.set_snapshot(snap);
    on_line(&mut a, "add gift cards");
    let whole = "enter start a new session in acme/shop-app (Personal), on any machine";
    assert!(footer(&a).starts_with(whole), "{}", footer(&a));
    // Where there is less room the way out stays: the sentence gets shorter, then the machine goes.
    let foot = |a: &App, w| a.assistant_footer(w);
    assert_eq!(
        foot(&a, 80),
        "enter start in acme/shop-app (Personal), any machine · esc back"
    );
    assert_eq!(
        foot(&a, 60),
        "enter start in acme/shop-app (Personal) · esc back"
    );
    for w in 24..140 {
        let foot = foot(&a, w);
        assert!(foot.contains("esc back"), "{w}: {foot}");
        assert!(foot.chars().count() + 3 <= w, "{w}: {foot}");
    }
    // The header leaves a version out before it cuts one.
    let text = screen(&a, 80, 24);
    assert!(text.contains("All profiles · pooltime v"), "{text}");
    assert!(!text.contains("Claude Code v"), "{text}");
    assert!(screen(&a, 120, 24).contains("· Claude Code v"));
    let (_, id) = starts(press(&mut a, KeyCode::Enter));
    let new = Started {
        machine: "b".into(),
        job_id: "j9".into(),
        session_id: None,
        attach: false,
        row: None,
    };
    a.started(&id, Some(new), Instant::now());
    let said = "started in acme/shop-app (Personal), on b · under Working";
    assert_eq!(footer(&a), said);
}

/// The keys are where the lavender is.
#[test]
fn only_the_field_that_has_the_keys_looks_like_it() {
    use crate::fleet::view::ui::{GREY, LAVENDER};
    let mut a = fleet(paged(home(vec![several(1, "one")])));
    let colors = |a: &App| {
        let buf = rendered(a, 120, 40);
        let (x, y) = find(&buf, "Decisions");
        let cursor = buf[(x - 1, y + 1)].fg;
        let page = [fg_at(&buf, "▸ 1 of 3").0, fg_at(&buf, "1  The red").0];
        let (_, bottom) = find_below(&buf, "acme/shop-app", y + 1);
        assert!([page[0], page[1]].contains(&cursor));
        (page, buf[(0, bottom)].fg)
    };
    assert_eq!(colors(&a), ([LAVENDER; 2], GREY));
    ch(&mut a, '/');
    assert_eq!(colors(&a), ([GREY; 2], LAVENDER));
    type_text(&mut a, "in acme/shop-app");
    assert_eq!(colors(&a), ([GREY; 2], LAVENDER));
    press(&mut a, KeyCode::Esc);
    assert_eq!(colors(&a), ([LAVENDER; 2], GREY));
    // What was left there names the key that goes back to it.
    let buf = rendered(&a, 120, 40);
    assert_eq!(fg_at(&buf, "/ in acme/shop-app").0, LAVENDER);
}

/// The item under the cursor goes while the line is written: every key is still text.
#[test]
fn a_refresh_never_makes_commands_of_what_is_typed_on_the_line() {
    let mut a = on_page();
    on_line(&mut a, "ta");
    load(
        &mut a,
        overview(vec![ask(2, "two", "B?")], vec![], vec![]),
        vec![],
    );
    load(&mut a, overview(vec![], vec![], vec![]), vec![]);
    type_text(&mut a, "xl u");
    row_with(&lines_of(&a, 120, 40), "❯ taxl u");
}

#[test]
fn completions_where_words_are_typed() {
    let mut a = on_page();
    on_line(&mut a, "look @");
    let offered =
        |a: &App| -> Vec<String> { a.suggestions().into_iter().map(|s| s.text).collect() };
    assert_eq!(
        offered(&a),
        ["@laptop", "@mini-1"],
        "machines, and no other project"
    );
    press(&mut a, KeyCode::Down);
    press(&mut a, KeyCode::Tab);
    row_with(&lines_of(&a, 120, 40), "❯ look @mini-1");
    assert!(footer(&a).contains("on mini-1"));
    press(&mut a, KeyCode::Esc);
    // At a question: the files of the session that asked.
    let mut a = on_page();
    let mut snap = a.snap.clone();
    snap.machines[0]
        .capabilities
        .push(capability::LIST_FILES.into());
    let mut s = done_session("s-one", vec![], None);
    s.machine = "laptop".into();
    snap.sessions.push(s);
    a.set_snapshot(snap);
    say(&mut a, "as in @Kett");
    let t = Instant::now();
    assert_eq!(a.files_wanted(t), None);
    assert_eq!(
        a.files_wanted(t + Duration::from_secs(5)),
        Some(("s-one".into(), "Kett".into()))
    );
    a.files_answered("s-one".into(), "Kett".into(), vec!["src/Kettle.rs".into()]);
    assert_eq!(offered(&a), ["@src/Kettle.rs"]);
    row_with(&lines_of(&a, 80, 24), "@src/Kettle.rs");
    press(&mut a, KeyCode::Tab);
    assert_eq!(a.assistant.reply_text().trim(), "as in @src/Kettle.rs");
}

fn say(a: &mut App, text: &str) {
    ch(a, ' ');
    type_text(a, text);
}

/// While a note is typed its item's numbers and `tab` are text.
#[test]
fn a_note_takes_the_keys_from_the_answers() {
    use crate::fleet::view::ui::{GREY, LAVENDER};
    let mut v = taste(1, "one", "The red kettle");
    v["kind"] = json!("would_reply");
    v["reply"] = json!("The red kettle");
    let mut a = paged(home(vec![v, ask(2, "two", "B?")]));
    let number = |a: &App| fg_at(&rendered(a, 120, 40), "1  The red").0;
    assert_eq!(number(&a), LAVENDER);
    assert!(screen(&a, 120, 40).contains("tab agree"));
    ch(&mut a, 'w');
    assert_eq!(footer(&a), "enter mark it wrong · esc drop it");
    assert_eq!(number(&a), GREY);
    assert!(!screen(&a, 120, 40).contains("tab agree"));
    press(&mut a, KeyCode::Esc);
    assert_eq!(number(&a), LAVENDER);
}
