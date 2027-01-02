//! The paths in the page's questions, sessions' words and plans open their files.

use std::collections::BTreeMap;

use pooltime_plugin::Belongs;
use ratatui::backend::CrosstermBackend;

use super::asked::{able, ask, at_dialog, at_prompts, of, page_of, prompt};
use super::*;
use crate::fleet::proto::OpenPlan;
use crate::fleet::view::app::Pointer;
use crate::fleet::view::links::Links;
use crate::fleet::view::testterm::Term;
use crate::fleet::view::ui;

const SHOT: &str =
    "/Users/me/app/docs/superpowers/mocks/2027-01-01-banner-card/paywall-coming-soon-light.png";

/// The links of the page's frame: each address with its text, the rows of one put together.
fn links_of(p: &mut Page_) -> BTreeMap<String, String> {
    p.screen();
    let mut all = BTreeMap::new();
    for l in hit(p).links {
        all.entry(l.url)
            .or_insert_with(String::new)
            .push_str(&l.text);
    }
    all
}

fn hit(p: &Page_) -> ui::Hit {
    let area = ratatui::layout::Rect::new(0, 0, p.size.0, p.size.1);
    ui::hit(&p.app, area, p.now, NOW)
}

fn serve(p: &mut Page_) {
    p.app.links = Some(Links::fixed("http://l"));
    p.screen();
}

/// The made-up day with `text` in the open question, its first option labelled `label` and told
/// `more`.
fn asking(text: &str, label: &str, more: &str, size: (u16, u16)) -> Page_ {
    let mut l = day();
    l["questions"] = json!({ "Q1": question(text, HOUR, &[label, "Leave it"]) });
    l["questions"]["Q1"]["options"][0]["text"] = json!(more);
    let mut p = Page_::open(&l, size);
    p.screen();
    p
}

#[test]
fn a_path_in_a_question_is_one_link_however_it_is_broken() {
    let text = format!("Is the picture at {SHOT} right?");
    for width in [50, 64, 80, 104, 200] {
        let mut p = asking(&text, "Yes", "", (width, 60));
        let bare = p.screen();
        assert!(hit(&p).links.is_empty(), "no link server yet");
        serve(&mut p);
        assert_eq!(p.screen(), bare, "it looks as it did");
        let want = format!("http://l/mini-1/s-assistant{SHOT}");
        assert_eq!(
            links_of(&mut p),
            BTreeMap::from([(want, SHOT.to_owned())]),
            "{width}"
        );
        let buf = p.buffer();
        let marked = (0..buf.area.height).any(|y| {
            (0..width).any(|x| buf[(x, y)].underline_color != ratatui::style::Color::Reset)
        });
        assert!(!marked, "the marks are gone");
    }
}

#[test]
fn a_path_in_a_choice_opens_and_the_rest_of_the_row_chooses() {
    let mut p = asking(
        "Which one?",
        "Take docs/new.md",
        "It is as [the old one](/Users/me/old.md:12) was, see ~/notes.txt.",
        (104, 40),
    );
    serve(&mut p);
    let urls: Vec<String> = links_of(&mut p).into_keys().collect();
    // The assistant's session has no folder here: a relative name is no link.
    assert_eq!(
        urls,
        [
            "http://l/mini-1/s-assistant/Users/me/old.md?line=12#L12",
            "http://l/mini-1/s-assistant/~/notes.txt",
        ]
    );
    let h = hit(&p);
    let l = h.links[0].clone();
    let Pointer::PageLink(Some(_), url) = h.at(l.x, l.y) else {
        panic!("{:?}", h.at(l.x, l.y));
    };
    let at = p.page().at.clone();
    let click = MouseEventKind::Down(MouseButton::Left);
    let pointer = Pointer::PageLink(None, url.clone());
    assert_eq!(
        p.app.handle_mouse(click, pointer, p.now),
        Action::OpenUrl(url)
    );
    assert_eq!(p.page().at, at);
    assert!(p.app.lists.held.is_empty(), "nothing was chosen");
}

#[test]
fn what_is_no_path_is_no_link() {
    let text =
        "e.g. v1.2 of example.com, 1/2 done, see https://example.com/a/b.html and [x](more) \
        and [y](mailto:me@example.com), /etc, and/or";
    let mut p = asking(text, "Yes", "n/a", (104, 40));
    serve(&mut p);
    assert_eq!(links_of(&mut p), BTreeMap::new());
}

/// What a session asks, with what it wrote before: files of its folder, on its machine.
#[test]
fn a_sessions_words_link_its_files() {
    let mut f = able();
    at_dialog(&mut f, "cart", "d1", "Is it right?", HOUR);
    of(&mut f, "cart").info.cwd = "/Users/me/shop".into();
    let mut p = page_of(f, (60, 80));
    p.app.links = Some(Links::fixed("http://l"));
    let said = format!(
        "I drew it, see [the card]({SHOT}).\n\n```\ncat out/build.log\n```\n\n\
         | File | Then |\n|---|---|\n| `src/cart.rs:7` | **docs/a.md** |\n\n- /tmp/x.txt, \
         but [docs/b.md](https://example.com/b) and [README.md](mailto:me@example.com)"
    );
    let belongs = Belongs {
        said,
        ..Belongs::default()
    };
    p.read_with(
        vec![ask(
            "Is src/main.rs right?",
            false,
            &[("Yes", ""), ("No", "")],
        )],
        vec![belongs],
    );
    p.key(KeyCode::Enter);
    let at = |path: &str| format!("http://l/mini-1/s-cart{path}");
    let all = links_of(&mut p);
    let want = [
        (at(SHOT), "the card"),
        (at("/Users/me/shop/docs/a.md"), "docs/a.md"),
        (at("/Users/me/shop/out/build.log"), "out/build.log"),
        (at("/Users/me/shop/src/cart.rs?line=7#L7"), "src/cart.rs:7"),
        (at("/Users/me/shop/src/main.rs"), "src/main.rs"),
        (at("/tmp/x.txt"), "/tmp/x.txt"),
    ];
    for (url, text) in &want {
        let got = all.get(url).map(|t| t.replace(' ', ""));
        assert_eq!(
            got,
            Some(text.replace(' ', "")),
            "{url}\n{all:#?}\n{}",
            p.screen()
        );
    }
    assert_eq!(all.len(), want.len(), "{all:#?}");
}

#[test]
fn a_path_in_a_plan_and_in_a_command_opens() {
    let mut f = able();
    let i = &mut of(&mut f, "cart").info;
    (i.state, i.status) = (SessionState::Blocked, Some(SessionStatus::Waiting));
    i.waiting_for = Some("permission prompt".into());
    of(&mut f, "cart").info.plan = Some(OpenPlan {
        id: "p1".into(),
        text: format!("# The plan\n\n1. Draw it into {SHOT}\n2. Show it"),
        cut: false,
    });
    let mut p = page_of(f, (60, 60));
    p.app.links = Some(Links::fixed("http://l"));
    p.screen();
    let all = links_of(&mut p);
    let want = format!("http://l/mini-1/s-cart{SHOT}");
    assert_eq!(
        all.get(&want).map(String::as_str),
        Some(SHOT),
        "{all:#?}\n{}",
        p.screen()
    );

    let mut f = able();
    at_prompts(&mut f, "images", &["p1"]);
    let mut p = page_of(f, (60, 60));
    p.app.links = Some(Links::fixed("http://l"));
    p.screen();
    let command = format!("cp {SHOT} /tmp/card.png");
    p.read_prompt(prompt("p1", "Bash", &[("command", &command)]));
    let all = links_of(&mut p);
    let want = format!("http://l/mini-1/s-images{SHOT}");
    assert_eq!(
        all.get(&want).map(String::as_str),
        Some(SHOT),
        "{all:#?}\n{}",
        p.screen()
    );
    assert!(
        all.contains_key("http://l/mini-1/s-images/tmp/card.png"),
        "{all:#?}"
    );
}

/// A session on the view's own machine has `file://` links, but not to a file that is elsewhere.
#[test]
fn a_file_of_another_machine_is_asked_for_there() {
    let dir = tempfile::tempdir().unwrap();
    let here = dir.path().join("here.md");
    std::fs::write(&here, "x").unwrap();
    let here = here.to_str().unwrap().to_owned();
    // Only paths under these start a link.
    if !["/tmp/", "/private/", "/var/"]
        .iter()
        .any(|s| here.starts_with(s))
    {
        return;
    }
    let mut p = asking(
        &format!("{here} and /Users/me/a#b.md"),
        "Yes",
        "",
        (200, 40),
    );
    p.app.agent_machine = Some("mini-1".into());
    serve(&mut p);
    let urls: Vec<String> = links_of(&mut p).into_keys().collect();
    assert_eq!(
        urls,
        [
            format!("file://{here}"),
            "http://l/mini-1/s-assistant/Users/me/a%23b.md".to_owned(),
        ]
    );
    // Its link server may be another one later.
    p.app.links = Some(Links::fixed("http://m"));
    let urls: Vec<String> = links_of(&mut p).into_keys().collect();
    assert_eq!(urls[1], "http://m/mini-1/s-assistant/Users/me/a%23b.md");
}

/// What goes to the terminal: the frame as it is, the links on it, and none where one was.
#[test]
fn the_terminal_gets_the_links_and_loses_those_that_left() {
    let size = (104, 40);
    let mut p = asking("Is /tmp/shot.png right?", "Yes", "", size);
    serve(&mut p);
    let frame = p.buffer();
    let shown = hit(&p);
    let paint = |hit: &ui::Hit, before: &[ui::Link]| {
        let mut out = Vec::new();
        let mut backend = CrosstermBackend::new(&mut out);
        crate::fleet::view::paint_links(&mut backend, &frame, hit, before).unwrap();
        out
    };
    let mut term = Term::new(size.1, size.0);
    term.feed(&paint(&shown, &[]));
    let links = term.links();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0].url, "http://l/mini-1/s-assistant/tmp/shot.png");
    assert_eq!(links[0].rows[0].2, "/tmp/shot.png");
    // The same cells, which ratatui doesn't write again: the link goes all the same.
    let none = ui::Hit::default();
    term.feed(&paint(&none, &shown.links));
    assert_eq!(term.links(), []);
}

/// The list's own detail under a question, and what an opened request says.
#[test]
fn a_detail_and_an_opened_request_link_their_files() {
    let mut l = day();
    l["questions"] = json!({ "Q1": question("Right?", HOUR, &["Yes", "No"]) });
    l["questions"]["Q1"]["detail"] = json!("## See `/tmp/detail.md`");
    l["requests"]["R5"]["words"] = json!("the price as in /tmp/prices.md, please");
    let mut p = Page_::open(&l, (80, 60));
    serve(&mut p);
    let urls: Vec<String> = links_of(&mut p).into_keys().collect();
    assert_eq!(urls, ["http://l/mini-1/s-assistant/tmp/detail.md"]);
    p.page_mut().open = Some(Open::Request(5));
    p.page_mut().at = Spot::Request(5);
    p.screen();
    let all = links_of(&mut p);
    let want = "http://l/mini-1/s-sale/tmp/prices.md";
    assert!(all.contains_key(want), "{all:#?}\n{}", p.screen());
}

/// What the review of the change found, each case.
#[test]
fn a_named_link_opens_its_address_and_nothing_else() {
    let mut f = able();
    at_dialog(&mut f, "cart", "d1", "Is it right?", HOUR);
    of(&mut f, "cart").info.cwd = "/Users/me/shop".into();
    let mut p = page_of(f, (100, 80));
    p.app.links = Some(Links::fixed("http://l"));
    let said = "- [docs/a.md](file:///Users/me/other/a.md)\n\
        - [report.md](</Users/me/My Docs/report.md>)\n\
        - [app.rs](src/my%20dir/app.rs)\n\
        - [notes.md](/etc/x/notes.md)\n\
        - [Makefile](Makefile)\n\
        - [page.tsx](src/app/(auth)/page.tsx)\n\
        - [notes](docs/t.md \"The title\")\n\
        - [more](<docs/u.md>  'Another') and https://x.com/(g)/?file=docs/no.md\n\
        - [old](</tmp/The '90s/Rock 'n Roll.md>)\n\
        - /tmp/Bob’s.md and {\"url\":\"https://x.com\",\"file\":\"/tmp/j.md\"}\n\
        - http://localhost:8080/docs/index.html and https://x.com/?file=docs/q.md\n\n\
        | docs/h.md | x |\n|---|---|\n| y | z |";
    let belongs = Belongs {
        said: said.into(),
        ..Belongs::default()
    };
    p.read_with(
        vec![ask("Go?", false, &[("Yes", ""), ("No", "")])],
        vec![belongs],
    );
    p.key(KeyCode::Enter);
    let at = |path: &str| format!("http://l/mini-1/s-cart{path}");
    let want = BTreeMap::from([
        (at("/Users/me/other/a.md"), "docs/a.md".to_owned()),
        (at("/Users/me/My%20Docs/report.md"), "report.md".to_owned()),
        (
            at("/Users/me/shop/src/my%20dir/app.rs"),
            "app.rs".to_owned(),
        ),
        (at("/etc/x/notes.md"), "notes.md".to_owned()),
        (at("/Users/me/shop/Makefile"), "Makefile".to_owned()),
        (at("/Users/me/shop/docs/h.md"), "docs/h.md".to_owned()),
        (at("/Users/me/shop/docs/t.md"), "notes".to_owned()),
        (at("/Users/me/shop/docs/u.md"), "more".to_owned()),
        (
            at("/tmp/The%20%2790s/Rock%20%27n%20Roll.md"),
            "old".to_owned(),
        ),
        (at("/tmp/Bob%E2%80%99s.md"), "/tmp/Bob’s.md".to_owned()),
        (at("/tmp/j.md"), "/tmp/j.md".to_owned()),
    ]);
    assert_eq!(links_of(&mut p), want, "{}", p.screen());
}

/// Text that is shown as it was written: quotes of the page's own, bold marks, a name for something
/// else, and the reason for a pick beside its choice.
#[test]
fn as_written_too() {
    let mut l = day();
    let text = "[docs/b.md](https://example.com/b) or /tmp/bold.md?";
    l["questions"] = json!({ "Q1": question(text, HOUR, &["Yes", "No"]) });
    l["questions"]["Q1"]["detail"] = json!("see **/tmp/detail.md** ok");
    l["questions"]["Q1"]["pick"] = json!(1);
    l["questions"]["Q1"]["why"] = json!("as in /tmp/why.md");
    l["requests"]["R5"]["words"] = json!("/tmp/first.md is like /tmp/last.md");
    let mut p = Page_::open(&l, (200, 60));
    serve(&mut p);
    let ends = |p: &mut Page_| -> Vec<String> {
        let urls = links_of(p).into_keys();
        urls.map(|u| u.rsplit('/').next().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        ends(&mut p),
        ["bold.md", "detail.md", "why.md"],
        "{}",
        p.screen()
    );
    p.page_mut().open = Some(Open::Request(5));
    p.page_mut().at = Spot::Request(5);
    p.screen();
    let all = ends(&mut p);
    assert!(all.contains(&"first.md".into()), "{all:?}");
    assert!(all.contains(&"last.md".into()), "{all:?}");
}

/// A link that leaves from over the second half of a wide letter leaves the letter.
#[test]
fn a_link_that_leaves_keeps_the_wide_letter_there() {
    let mut frame = Buffer::empty(ratatui::layout::Rect::new(0, 0, 10, 1));
    frame.set_string(0, 0, "日本語", ratatui::style::Style::new());
    let was = ui::Link {
        x: 3,
        y: 0,
        text: "a.md".into(),
        url: "http://l/a.md".into(),
        fg: None,
        bold: false,
    };
    let mut term = Term::new(1, 10);
    term.feed("\x1b[H日本語".as_bytes());
    let before = term.picture();
    let mut out = Vec::new();
    let mut backend = CrosstermBackend::new(&mut out);
    let none = ui::Hit::default();
    crate::fleet::view::paint_links(&mut backend, &frame, &none, &[was]).unwrap();
    term.feed(&out);
    assert_eq!(term.picture(), before);
}
