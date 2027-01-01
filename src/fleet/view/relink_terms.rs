//! [`Relink`]'s output on a terminal that is not the one it models ([`super::testterm`]): links
//! aside, the screen, the cursor and the pen must be what the session's own output gives.

use super::links::Target;
use super::relink::Relink;
use super::testterm::{n, Linked, Term};

const BASE: &str = "http://127.0.0.1:9/t/mini/s-1";

fn target() -> Target {
    Target {
        base: Some(BASE.into()),
        cwd: "/Users/me/app".into(),
    }
}

fn link(rows: &[&str], path: &str) -> Linked {
    let rows = rows.iter().map(|r| (*r).to_owned()).collect();
    (rows, format!("{BASE}{path}"))
}

/// A terminal with the session's output on it as it is, and one with it relinked.
struct Both {
    relink: Relink,
    plain: Term,
    linked: Term,
    /// All sent to `linked` since it was last emptied, and what of it was ours.
    out: Vec<u8>,
    ours: usize,
}

impl Both {
    fn new(rows: u16, cols: u16) -> Both {
        Both {
            relink: Relink::new(target(), n(rows), n(cols)),
            plain: Term::new(rows, cols),
            linked: Term::new(rows, cols),
            out: Vec::new(),
            ours: 0,
        }
    }

    /// The same again, compared; `why` says what it was.
    fn read(&mut self, bytes: &[u8], why: &dyn Fn() -> String) {
        let out = self.relink.apply(bytes);
        self.plain.feed(bytes);
        self.linked.feed(&out);
        self.ours += out.len().saturating_sub(bytes.len());
        self.out.extend(out);
        let (got, want) = (self.linked.picture(), self.plain.picture());
        if got == want {
            return;
        }
        let row = |p: &super::testterm::Picture, r: usize| -> String {
            p.rows[r].iter().map(|c| c.text.as_str()).collect()
        };
        for r in 0..want.rows.len() {
            if got.rows[r] != want.rows[r] {
                eprintln!("row {r}: {:?}\n is not {:?}", row(&got, r), row(&want, r));
                for (g, w) in got.rows[r].iter().zip(&want.rows[r]) {
                    if g != w {
                        eprintln!("  {g:?}\n  {w:?}");
                    }
                }
            }
        }
        eprintln!(
            "cursor {:?} {} is not {:?} {}\npen {:?}\nis not {:?}\nlink {} is not {}\n{:?}",
            got.cursor,
            got.wraps,
            want.cursor,
            want.wraps,
            got.pen,
            want.pen,
            got.pen_link,
            want.pen_link,
            got.mode ^ want.mode
        );
        panic!("after {}", why());
    }

    fn resize(&mut self, rows: u16, cols: u16) {
        self.relink.resize(n(rows), n(cols));
        self.plain.resize(rows, cols);
        self.linked.resize(rows, cols);
    }
}

/// `reads` relinked, compared after each.
fn both(rows: u16, cols: u16, reads: &[&str]) -> Both {
    let mut b = Both::new(rows, cols);
    for r in reads {
        b.read(r.as_bytes(), &|| format!("{r:?}"));
    }
    b
}

/// What Claude Code 2.1.354 (the questions: 2.1.358) sent, recorded with the terminal's questions answered as the named
/// terminal does: a line `size ROWS COLS`, and then one for each frame; `mark` where the links
/// are looked at before a key is pressed.
fn recorded(name: &str) -> Vec<String> {
    let text = match name {
        "iterm2" => include_str!("../../../tests/fixtures/claude-code-screen/iterm2.txt"),
        "ghostty" => include_str!("../../../tests/fixtures/claude-code-screen/ghostty.txt"),
        "question" => include_str!("../../../tests/fixtures/claude-code-screen/question.txt"),
        "question-keys" => {
            include_str!("../../../tests/fixtures/claude-code-screen/question-keys.txt")
        }
        "question-tall" => {
            include_str!("../../../tests/fixtures/claude-code-screen/question-tall.txt")
        }
        "question-markdown" => {
            include_str!("../../../tests/fixtures/claude-code-screen/question-markdown.txt")
        }
        "question-dash" => {
            include_str!("../../../tests/fixtures/claude-code-screen/question-dash.txt")
        }
        _ => include_str!("../../../tests/fixtures/claude-code-screen/layouts.txt"),
    };
    let plain = |l: &str| {
        l.replace("\\e", "\x1b")
            .replace("\\r", "\r")
            .replace("\\n", "\n")
            .replace("\\a", "\x07")
            .replace("\\\\", "\\")
    };
    text.lines().map(plain).collect()
}

/// A recording played; the links after each of its sizes, and at its marks.
fn play(name: &str) -> Vec<Vec<Linked>> {
    let mut b: Option<Both> = None;
    let mut out = Vec::new();
    for l in recorded(name) {
        if let Some(size) = l.strip_prefix("size ") {
            let (rows, cols) = size.split_once(' ').unwrap();
            let (rows, cols) = (rows.parse().unwrap(), cols.parse().unwrap());
            match b.as_mut() {
                Some(b) => {
                    out.push(b.linked.texts());
                    b.resize(rows, cols);
                }
                None => b = Some(Both::new(rows, cols)),
            }
        } else if l == "mark" {
            out.extend(b.as_ref().map(|b| b.linked.texts()));
        } else if let Some(b) = b.as_mut() {
            b.read(l.as_bytes(), &|| format!("{l:?}"));
        }
    }
    out.push(b.unwrap().linked.texts());
    out
}

const FOLDER: &str = "/Users/me/git/app/.claude/worktrees/agent-x/docs/superpowers/mocks/";

/// A resize redraws the screen, with an erase of each row (iTerm2) or of the screen (Ghostty):
/// links are back right after it.
#[test]
fn links_are_back_after_a_resize() {
    for name in ["iterm2", "ghostty"] {
        let light = format!("{FOLDER}2026-12-21-navigator-card/paywall-coming-soon-light.png");
        let site = format!("{FOLDER}2026-12-21-navigator-card/site-landing-412.png");
        let notes = link(
            &["docs/notes.md:12"],
            "/Users/me/app/docs/notes.md?line=12#L12",
        );
        let screen = |a: &str, b: &str| {
            let first = format!("{FOLDER}{a}");
            vec![
                link(
                    &[
                        &first,
                        &format!("{b}navigator-card/paywall-coming-soon-light.png"),
                    ],
                    &light,
                ),
                link(
                    &[&first, &format!("{b}navigator-card/site-landing-412.png")],
                    &site,
                ),
                notes.clone(),
            ]
        };
        let got: Vec<Vec<Linked>> = play(name)
            .into_iter()
            .map(|l| l.into_iter().filter(|l| l.1.starts_with(BASE)).collect())
            .collect();
        assert_eq!(
            got,
            [screen("2026-12-21-", ""), screen("2", "026-12-21-")],
            "{name}"
        );
    }
}

/// Every place Claude Code breaks a long path in, at two widths: each is one link, to all of it.
#[test]
fn a_long_path_is_one_link_in_every_kind_of_text() {
    for (size, links) in play("layouts").into_iter().enumerate() {
        let ours: Vec<Linked> = links
            .into_iter()
            .filter(|l| l.1.starts_with(BASE))
            .collect();
        let mut names = String::new();
        for (rows, url) in &ours {
            let path = url.strip_prefix(BASE).unwrap();
            assert_eq!(rows.concat(), path, "size {size}");
            let name = path
                .strip_prefix(FOLDER)
                .and_then(|p| p.strip_prefix("2026-12-21-navigator-card/"))
                .unwrap_or_else(|| panic!("{path}"));
            names.push(name.chars().next().unwrap());
        }
        // The user's message, an answer, a quote, code and a table. (A list's item too, but the
        // end of its path is a link of Claude Code's own.)
        assert_eq!(names, "uqert", "size {size}: {ours:#?}");
    }
}

/// The folder of the paths in the recorded questions (2.1.358), 91 characters long.
const SHOTS: &str = "/Users/me/git/app/.claude/worktrees/x-nightly-fee-check/build/qa/\
                     x-nightly-fee-check/shots/";

/// The links of ours, as the rows they are on.
fn ours(links: Vec<Linked>) -> Vec<Linked> {
    links
        .into_iter()
        .filter(|l| l.1.starts_with(BASE))
        .collect()
}

/// A path in a question's text and in an option's description, at three widths: the first as it
/// was reported (the row happens to end in a hyphen), one where a whole path fits a row.
#[test]
fn a_path_in_a_question_is_one_link() {
    let (mail, after, before) = (
        format!("{SHOTS}fee-check-email.png"),
        format!("{SHOTS}after.png"),
        format!("{SHOTS}before.png"),
    );
    let got: Vec<Vec<Linked>> = play("question").into_iter().map(ours).collect();
    // Where each path is broken, in characters; 0 where it is not.
    let want = [[95, 0, 0], [79, 63, 79], [63, 47, 63]].map(|at| {
        let mut links = vec![link(
            &["docs/notes.md:12"],
            "/Users/me/app/docs/notes.md?line=12#L12",
        )];
        for (path, at) in [&mail, &after, &before].into_iter().zip(at) {
            let rows = [&path[..at], &path[at..]];
            links.push(link(&rows[usize::from(at == 0)..], path));
        }
        links
    });
    assert_eq!(got, want);
}

/// The same once another option is chosen, and in the next question, which takes several answers.
#[test]
fn a_question_keeps_its_links_as_keys_are_pressed() {
    let broken = |names: [(&str, usize); 3]| {
        names.map(|(name, at)| {
            let path = format!("{SHOTS}{name}");
            link(&[&path[..at], &path[at..]], &path)
        })
    };
    let notes = link(
        &["docs/notes.md:12"],
        "/Users/me/app/docs/notes.md?line=12#L12",
    );
    let first = broken([
        ("fee-check-email.png", 79),
        ("after.png", 63),
        ("before.png", 79),
    ]);
    let first = [&[notes], &first[..]].concat();
    let next = broken([("mails.html", 66), ("all.png", 80), ("none.png", 80)]).to_vec();
    let got: Vec<Vec<Linked>> = play("question-keys").into_iter().map(ours).collect();
    assert_eq!(got, [first.clone(), first, next.clone(), next]);
}

/// One taller than the screen: its title isn't in view at first, then its keys aren't either, and
/// at last not even the chosen option. Then it could be a drawing in an answer, and neither row
/// has a link rather than one to a wrong file.
#[test]
fn a_question_taller_than_the_screen_has_links() {
    let files = ["fee-check-email.png", "after.png", "before.png"].map(|n| format!("{SHOTS}{n}"));
    let [mail, ..] = &files;
    let whole = link(&[&mail[..95], &mail[95..]], mail);
    let mut got = Vec::new();
    for links in play("question-tall") {
        let links = ours(links);
        for (_, url) in &links {
            let right = files.iter().any(|f| url.ends_with(f.as_str()));
            assert!(right || url.ends_with("docs/notes.md?line=12#L12"), "{url}");
        }
        got.push(links.contains(&whole));
    }
    assert_eq!(got, [true, true, true, false]);
}

/// Any rows of a question alone on the screen: a link is to one of its files, or there is none.
#[test]
fn part_of_a_question_has_no_link_to_a_wrong_file() {
    let lines = recorded("question-keys");
    let mut b = Both::new(40, 96);
    for l in lines[1..].iter().take_while(|l| *l != "mark") {
        b.read(l.as_bytes(), &|| format!("{l:?}"));
    }
    let picture = b.plain.picture();
    let text = |r: usize| -> String { picture.rows[r].iter().map(|c| c.text.as_str()).collect() };
    let rows: Vec<String> = (0..40).map(text).collect();
    let files = ["fee-check-email.png", "after.png", "before.png"];
    let mut linked = 0;
    for height in 3..16 {
        for top in 0..=40 - height {
            let part: Vec<&str> = rows[top..top + height]
                .iter()
                .map(|r| r.trim_end())
                .collect();
            // The rest of a path whose start is off the top is no link; what is one is whole.
            let t = both(
                height as u16,
                96,
                &[&format!("\x1b[2J\x1b[H{}", part.join("\r\n"))],
            );
            for (_, url) in ours(t.linked.texts()) {
                let right = files.iter().any(|f| url.ends_with(&format!("{SHOTS}{f}")));
                let notes = url.ends_with("/Users/me/app/docs/notes.md?line=12#L12");
                assert!(right || notes, "{url} in {part:#?}");
                linked += usize::from(right);
            }
        }
    }
    assert!(linked > 100, "{linked}");
}

/// A menu that an answer quotes makes no question of the text around it.
#[test]
fn a_menu_in_an_answer_is_no_question() {
    let folder = format!("/Users/me/git/app/docs/{}", "d".repeat(40));
    let readme = vec![link(&["README.md"], "/Users/me/app/README.md")];
    let menu = "  ❯ 1. Yes\r\n    2. No";
    let end = format!("{}\r\n❯ ", "─".repeat(folder.len() + 4));
    for (top, between) in [
        ("  text before", "\r\n⏺ Another answer. The menu:\r\n"),
        ("❯ go", "\r\n⏺ Another answer. The menu:\r\n"),
        ("  text before", "\r\n"),
    ] {
        let screen = format!(
            "{top}\r\n\r\n  {folder}\r\n  README.md is new\r\n{between}\r\n{menu}\r\n\r\n{end}"
        );
        let b = both(16, folder.len() as u16 + 4, &[&screen]);
        assert_eq!(b.linked.texts(), readme, "{top:?} {between:?}");
    }
    // A drawing over it.
    let screen = format!("  text\r\n  │ {folder}\r\n  │ README.md\r\n\r\n  then\r\n{menu}");
    let b = both(8, folder.len() as u16 + 6, &[&screen]);
    assert_eq!(b.linked.texts(), []);
    // Broken at the very edge, as an answer's text is.
    let (a, rest) = (&folder[..], "name.png");
    let whole = vec![link(&[a, rest], &format!("{folder}{rest}"))];
    let screen = format!("  text\r\n\r\n  {a}\r\n  {rest} ok\r\n\r\n{menu}\r\n\r\n{end}");
    let b = both(12, folder.len() as u16 + 2, &[&screen]);
    assert_eq!(b.linked.texts(), whole);
    // The user's message, with the menu pasted into it.
    let screen = format!("❯ {a}\r\n  {rest} ok\r\n{menu}\r\n\r\n{end}");
    let b = both(12, folder.len() as u16 + 3, &[&screen]);
    assert_eq!(b.linked.texts(), whole);
}

/// A Markdown link drawn as it was written: its name is a link only where that is the same file.
#[test]
fn the_name_of_a_link_is_no_other_file() {
    let here = |t: &str| link(&[t], &format!("/Users/me/app/{t}"));
    let there = || link(&["/Users/me/a/mail.png"], "/Users/me/a/mail.png");
    for (text, want) in [
        ("[mail.png](/Users/me/a/mail.png)", vec![there()]),
        ("[`mail.png`](/Users/me/a/mail.png)", vec![there()]),
        ("[the mail.png file](/Users/me/a/mail.png)", vec![there()]),
        ("[mail.png](https://example.com/mail.png)", vec![]),
        ("[notes.md](docs/notes.md#L12)", vec![]),
        (
            "[docs/a.md](docs/a.md)",
            vec![here("docs/a.md"), here("docs/a.md")],
        ),
        ("[docs/a.md](docs/a.md#L12)", vec![here("docs/a.md")]),
        ("[docs/a.md](#top)", vec![here("docs/a.md")]),
        ("[docs/a.md](docs/a.md?raw=1)", vec![here("docs/a.md")]),
        ("[docs/a.md](/docs/a.md)", vec![here("docs/a.md")]),
        ("[LICENSE.md](LICENSE)", vec![here("LICENSE.md")]),
        ("[README.md](/docs/README.md)", vec![]),
        ("[README.md](docs/)", vec![]),
        ("[my notes.md](docs/my%20notes.md)", vec![]),
        (
            "[mail.png](\x1b]8;;https://example.com/m\x1b\\https://example.com/m\x1b]8;;\x1b\\)",
            vec![],
        ),
        (
            "[docs/a.md] (see docs/b.md)",
            vec![here("docs/a.md"), here("docs/b.md")],
        ),
        (
            "[x] docs/a.md, [y](docs/b.md)",
            vec![here("docs/a.md"), here("docs/b.md")],
        ),
    ] {
        assert_eq!(ours(both(4, 90, &[text]).linked.texts()), want, "{text}");
    }
    // Broken inside the link, in a question.
    let title = format!("{}\r\n  Ask · Mail", "─".repeat(60));
    for (a, b, want) in [
        ("[mail.png", "](/Users/me/a/mail.png)", vec![there()]),
        ("[mail.png]", "(/Users/me/a/mail.png)", vec![there()]),
        (
            "[the mail.png",
            "picture](/Users/me/a/mail.png)",
            vec![there()],
        ),
        // Brackets that are no link's.
        ("[docs/a.md", "and more]", vec![here("docs/a.md")]),
    ] {
        let a = format!("{}{a}", "x ".repeat(27).split_at(54 - a.len()).0);
        let screen = format!("{title}\r\n  │ {a}\r\n  │ {b}");
        let got = both(6, 60, &[&screen]).linked.texts();
        assert_eq!(got, want, "{a:?} over {b:?}");
    }
}

/// Text in brackets over a row that starts with one of its own is no Markdown link.
#[test]
fn brackets_on_two_rows_are_no_link_of_markdown() {
    let here = |t: &str| link(&[t], &format!("/Users/me/app/{t}"));
    let (a, b) = (here("docs/a.md"), here("docs/b.md"));
    for (screen, want) in [
        (
            "⏺ Changed:\r\n  [docs/a.md]\r\n  (see docs/b.md)",
            vec![a.clone(), b.clone()],
        ),
        (
            "  ⎿  files: [docs/a.md]\r\n     (generated)",
            vec![a.clone()],
        ),
        (
            "⏺ x\r\n  [\"docs/a.md\",\r\n   \"docs/b.md\"]\r\n  (x)",
            vec![a, b],
        ),
    ] {
        assert_eq!(both(5, 60, &[screen]).linked.texts(), want, "{screen:?}");
    }
}

/// A list's item in an answer whose start is off the top looks like an option, but its full rows
/// run to the very edge, as no question's do.
#[test]
fn a_path_in_a_list_without_its_start_is_one_link() {
    let folder = format!("/Users/me/git/app/docs/{}", "d".repeat(40));
    let whole = link(&[&folder, "ab/name.png"], &format!("{folder}ab/name.png"));
    let screen = format!("  before\r\n  - item\r\n    1. {folder}\r\n       ab/name.png ok");
    let b = both(6, folder.len() as u16 + 7, &[&screen]);
    assert_eq!(b.linked.texts(), [whole]);
}

/// A path in an option's own line, with neither the title nor the keys in view.
#[test]
fn an_option_out_of_its_question_has_no_link_to_a_wrong_file() {
    let folder = format!("/Users/me/git/app/docs/{}", "d".repeat(40));
    for top in ["    1. One", "❯ go"] {
        for sign in ["❯", " "] {
            let option = format!("  {sign} 2. {folder}\r\n       ab/name.png\r\n    3. Three");
            let b = both(8, folder.len() as u16 + 9, &[&format!("{top}\r\n{option}")]);
            assert_eq!(b.linked.texts(), [], "{top:?} {sign:?}");
        }
    }
}

/// A question's text stands there as it was written, Markdown and all: a list's item goes on at
/// the left edge, and the name a link has is not a file of its own (its address is the file).
#[test]
fn markdown_in_a_question_links_its_files() {
    let broken = |name: &str, at: usize| {
        let path = format!("{SHOTS}{name}");
        match at {
            0 => link(&[&path], &path),
            _ => link(&[&path[..at], &path[at..]], &path),
        }
    };
    let want = [
        broken("fee-check-email.png", 73),
        broken("item-of-list.png", 99),
        broken("quote-of-it.png", 0),
        broken("code.png", 0),
        broken("d.png", 0),
    ];
    assert_eq!(
        play("question-markdown").pop().map(ours),
        Some(want.to_vec())
    );
}

/// A click on any row of the path finds the whole file, so it opens that and never reaches the
/// question.
#[test]
fn a_click_on_a_path_in_a_question_opens_the_file() {
    let lines = recorded("question");
    let mut b = Both::new(40, 112);
    for l in lines[1..].iter().take_while(|l| !l.starts_with("size ")) {
        b.read(l.as_bytes(), &|| format!("{l:?}"));
    }
    let links = b.linked.links();
    let mail = links.iter().find(|l| l.url.ends_with("email.png"));
    let mail = mail.expect("the path is a link");
    assert_eq!(mail.rows.len(), 2);
    for (row, col, text) in &mail.rows {
        for at in [*col, col + text.len() as u16 - 1] {
            let (row, press) = (*row, format!("\x1b[<0;{};{}M", at + 1, row + 1));
            assert_eq!(b.relink.url_at(row, at).as_ref(), Some(&mail.url));
            let click = format!("{press}{}", press.replace('M', "m"));
            let judged = super::clicks::Clicks::default().input(
                click.as_bytes(),
                std::time::Instant::now(),
                |r, c| b.relink.url_at(r, c),
            );
            assert_eq!(judged.open, [(mail.url.clone(), 0)]);
            assert!(judged.pass.is_empty(), "{:?}", judged.pass);
        }
    }
}

/// A drawing in an answer stands behind the same bar in the same column, but its full rows run to
/// the edge: one that ends where a question's would is not joined to the next.
#[test]
fn a_drawing_in_an_answer_is_no_question() {
    let folder = "/tmp/a-long-folder/of-drawings/one-";
    let text =
        |top: &str| format!("\x1b[2J\x1b[H{top}\r\n  │ {folder}\r\n  │ README.md is new\r\n");
    let cols = 4 + folder.len() as u16 + 2;
    let readme = link(&["README.md"], "/Users/me/app/README.md");
    let title = format!("{}\r\n  Ask · Folder", "─".repeat(usize::from(cols)));
    for (top, want) in [
        ("⏺ It is there:", vec![readme]),
        // Nothing says what it is in.
        ("", vec![]),
        (
            &title,
            vec![link(&[folder, "README.md"], &format!("{folder}README.md"))],
        ),
    ] {
        assert_eq!(both(8, cols, &[&text(top)]).linked.texts(), want, "{top:?}");
    }
}

/// A folder that really ends in a hyphen, over a line that starts with a file name: the file is
/// its own, unless the folder fills its row to the last column. That can't be told from a broken
/// path, in any text (docs/fleet.md).
#[test]
fn a_folder_that_ends_in_a_hyphen_is_not_joined_to_the_next_line() {
    let readme = link(&["README.md"], "/Users/me/app/README.md");
    let notes = link(&["notes.md"], "/Users/me/app/notes.md");
    let joined = format!("{SHOTS}fe-README.md");
    let full = link(&[&joined[..94], "README.md"], &joined);
    let got: Vec<Vec<Linked>> = play("question-dash").into_iter().map(ours).collect();
    assert_eq!(got, [vec![full, notes.clone()], vec![readme, notes]]);
}

/// Characters terminals draw and the model's store doesn't.
#[test]
fn characters_the_model_does_not_keep() {
    // What was reported: the file names were drawn over a column to the left.
    let odd = "\u{fffd} then /tmp/b.md and \u{fffd}\u{fffd} src/app.rs:10 end.";
    let b = both(4, 60, &[odd]);
    assert_eq!(
        b.linked.texts(),
        [
            link(&["/tmp/b.md"], "/tmp/b.md"),
            link(&["src/app.rs:10"], "/Users/me/app/src/app.rs?line=10#L10"),
        ]
    );
    // Bytes that are no text; controls of eight bits; a letter with more marks than are kept.
    let marks = "e\u{301}\u{302}\u{303}\u{304}\u{305}\u{306}\u{307}\u{308}\u{309}\u{30a}\u{30b}";
    for odd in [
        "\u{85}x",
        "\u{9b}x",
        "\u{200b}",
        "\u{200d}",
        "\u{ad}",
        "\u{feff}",
        "\u{17d8}",
        "👩\u{200d}💻",
        "🇫🇷",
        "👍🏽",
        "☎\u{fe0f}",
        "\u{1160}",
        "\u{ff9e}",
        "\u{7f}",
        "\0",
        marks,
    ] {
        both(
            4,
            60,
            &[
                &format!("/tmp/{odd}a.md and {odd} /tmp/b.md x"),
                "\r\n/tmp/c.md",
            ],
        );
        both(
            4,
            12,
            &[
                &format!("/tmp/{odd}a.md and {odd} /tmp/b.md x"),
                "\r\n/tmp/c.md",
            ],
        );
        both(4, 60, &[&format!("\x1b[1;5H{odd}\x1b[H/tmp/a.md {odd}")]);
        both(4, 60, &["/tmp/a.md", &format!("\r{odd}")]);
    }
    let mut b = Both::new(4, 60);
    for bytes in [&b"\xff /tmp/b.md \xe2\x82 /tmp/c.md"[..], b"\r\n/tmp/d.md"] {
        b.read(bytes, &|| format!("{bytes:?}"));
    }
}

/// Sequences on which the model's store differs from terminals, or that it doesn't have.
#[test]
fn sequences_the_model_does_not_follow() {
    let full = "123456789012345678/a"; // Fills a row.
    for s in [
        "\x1b[3;5r/tmp/a.md",
        "\x1b[3;5r\x1b[?6h/tmp/a.md\x1b[?6l",
        &format!("{full}\x1b[1D/tmp/a.md"),
        &format!("{full}\x1b[3D\x1b[P\x1b[1;1H/tmp/a.md"),
        &format!("{full}\x1b[P\r\n/tmp/a.md"),
        &format!("{full}\x1b[2@x /tmp/a.md"),
        &format!("{full}\x1b[X/b.md"),
        &format!("{full}\x1b[K/b.md"),
        &format!("{full}\x1b[1K/b.md"),
        &format!("{full}\x08/b.md"),
        &format!("{full}\x1b[A/b.md"),
        &format!("{full}\x1b[1B/b.md"),
        &format!("{full}\n/b.md"),
        &format!("{full}\x1b7\x1b[H/tmp/b.md\x1b8x/c.md"),
        &format!("{full}\t/b.md"),
        "/tmp/a.md\x1bE/tmp/b.md",
        "/tmp/a.md\x1bD/tmp/b.md",
        "/tmp/a.md\x1b[3;1H\x1bM\x1bM\x1bM/tmp/b.md",
        "\x1b[3;5r\x1b[H\x1bM/tmp/a.md",
        "/tmp/a.md long\x1b[2Z/tmp/b.md",
        "\x1b[4G\x1bH\r\t/tmp/a.md",
        "\x1b[3g\r\t/tmp/a.md",
        &format!("\x1b[?7l{full}/tmp/a.md\x1b[?7h\r\n/tmp/b.md"),
        "/tmp/a.md\x1b[3ax/b.md",
        "/tmp/a.md\x1b[1ex/b.md",
        "/tmp/a.md\x1b#8/tmp/b.md",
        "/tmp/a.md\x1b[5b",
        "\x1b[4h/tmp/a.md\r/tmp/b.md\x1b[4l",
        "\x1b(0/tmp/a.md\x1b(B/tmp/b.md",
        "/tmp/a.md\r\x1b[2L/tmp/b.md",
        "/tmp/a.md\r\n/tmp/b.md\x1b[A\x1b[M/tmp/c.md",
        "/tmp/a.md\x1b[!p/tmp/b.md",
        "/tmp/a.md\x1bc/tmp/b.md",
        "/tmp/a.md\x1b[?1049h/tmp/b.md\x1b[?1049l/tmp/c.md",
        "\x1b[31m\x1b7\x1b[32m/tmp/a.md\x1b8/tmp/b.md",
    ] {
        both(6, 20, &[s, " and /tmp/z.md", "\r\n/tmp/y.md"]);
        both(
            6,
            20,
            &["one\r\ntwo\r\nthree\r\nfour\r\nfive\r\nsix", s, "/x.md"],
        );
    }
}

/// Titles, colours, questions and keyboard modes leave links on.
#[test]
fn harmless_sequences_keep_links_on() {
    for s in [
        "\x1b]0;title\x07",
        "\x1b]2;title\x1b\\",
        "\x1b]10;?\x07",
        "\x1b]4;1;rgb:00/00/00\x07",
        "\x1b]52;c;aGk=\x07",
        "\x1b]9;Claude needs your permission\x07",
        "\x1b]9;4;3;\x07",
        "\x1b]7501;?\x07",
        "\x1b]133;A\x07",
        "\x1b[6n",
        "\x1b[?6n",
        "\x1b[c",
        "\x1b[>c",
        "\x1b[>0q",
        "\x1b[?u",
        "\x1b[>5u",
        "\x1b[<u",
        "\x1b[=5;1u",
        "\x1b[>4;2m",
        "\x1b[?2026$p",
        "\x1b[2 q",
        "\x1b[16t",
        "\x1b[22;2t",
        "\x1b[?25l",
        "\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?1004h\x1b[?2004h\x1b[?2031h",
        "\x1b=\x1b>",
        "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
        "\x1b[58;5;3m\x1b[59m\x1b[4:3m\x1b[24m",
    ] {
        let b = both(4, 40, &[&format!("{s}see{s} {s}/tmp/a.md{s} ok")]);
        assert_eq!(
            b.linked.texts(),
            [link(&["/tmp/a.md"], "/tmp/a.md")],
            "{s:?}"
        );
    }
}

/// Where the cursor's column isn't known, nothing is drawn, for it couldn't be put back.
#[test]
fn nothing_is_drawn_while_the_cursor_is_not_known() {
    for odd in ["☎\u{fe0f}", "👩\u{200d}💻", "\u{200b}", "🇫🇷", "\u{85}"] {
        let b = both(4, 60, &["/tmp/a", &format!(".md {odd} x")]);
        assert_eq!(b.ours, 0, "{odd:?}");
        // The next row starts at a column that is.
        let b = both(4, 60, &["/tmp/a", &format!(".md {odd} x"), "\x1b[2;1Hy"]);
        assert_eq!(
            b.linked.texts().len(),
            usize::from(odd != "\u{85}"),
            "{odd:?}"
        );
    }
}

/// `38;5;1` and `31` are the same red, but some terminals make only the second bright when bold.
#[test]
fn colours_keep_the_form_they_were_sent_in() {
    for c in [
        "38;5;1",
        "31",
        "38;5;9",
        "91",
        "48;5;4",
        "44",
        "104",
        "38;2;1;2;3",
        "38:5:2",
        "39",
    ] {
        let b = both(4, 40, &[&format!("\x1b[1;{c}m/tmp/a.md and")]);
        assert_eq!(b.linked.texts().len(), 1);
    }
}

/// A folder's name that ends near the edge, over a line starting with a file's.
#[test]
fn a_folder_that_only_ends_near_the_edge_is_whole() {
    let readme = link(&["README.md"], "/Users/me/app/README.md");
    for short in 1..=6 {
        for (head, under) in [("⏺ ", "  "), ("  - ", "    "), ("  ▎ ", "  ▎ ")] {
            let folder = "/Users/me/app/docs/product/onboarding";
            let cols = (head.chars().count() + folder.len() + short) as u16;
            let text = format!("⏺ Done\r\n\r\n{head}{folder}\r\n{under}README.md is new");
            let b = both(6, cols, &[&text]);
            assert_eq!(
                b.linked.texts(),
                std::slice::from_ref(&readme),
                "{head:?} {short}"
            );
        }
    }
}

/// Where what a text is part of is scrolled away, a row one short of the edge may be full (a
/// message's) or not (an answer's): no link either way, and none to a file that may be its rest.
#[test]
fn a_text_without_its_start_is_not_guessed_at() {
    let row = "  /Users/me/app/docs/product/onboarding";
    let readme = link(&["README.md"], "/Users/me/app/README.md");
    for (free, want) in [(1, vec![]), (2, vec![readme.clone()]), (3, vec![readme])] {
        let b = both(
            6,
            row.len() as u16 + free,
            &[&format!("\r\n\n{row}\r\n  README.md is new")],
        );
        assert_eq!(b.linked.texts(), want, "{free}");
    }
}

/// The bytes sent for a path shown many times grow with the times only, and a spinner over a
/// screen of links sends nothing but itself.
#[test]
fn a_spinner_over_links_draws_nothing_else() {
    let mut b = Both::new(40, 100);
    let mut screen = String::from("\x1b[?2026h");
    for r in 2..40 {
        screen.push_str(&format!("\x1b[{r};1H"));
        screen.push_str(&"/tmp/a.md ".repeat(9));
    }
    b.read((screen + "\x1b[?2026l").as_bytes(), &|| "a screen".into());
    assert_eq!(b.linked.links().len(), 38 * 9, "each a link of its own");
    b.ours = 0;
    for c in "✻✽✶✳✢·".chars() {
        let spin = format!("\x1b[?2026h\x1b[H\x1b[31m{c}\x1b[39m\x1b[?2026l");
        b.read(spin.as_bytes(), &|| spin.clone());
    }
    assert_eq!(b.ours, 0);
}

/// Numbers from a fixed seed (xorshift).
struct Dice(u64);

impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    fn pick<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.roll(all.len())]
    }
}

/// One thing a session may send, whole. `wild`: also what Claude Code doesn't.
fn token(d: &mut Dice, rows: u16, cols: u16, wild: bool) -> String {
    let r = 1 + d.roll(rows.into());
    let c = 1 + d.roll(cols.into());
    let few = 1 + d.roll(4);
    match d.roll(if wild { 30 } else { 18 }) {
        0..=3 => d
            .pick(&[
                "/tmp/a.md",
                "src/app.rs:10",
                "/Users/me/docs/",
                "README.md",
                "~/x.png",
                ".md",
                "/tmp/日本.md",
                "b/c.txt",
                "pages.html",
                "/tmp/e\u{301}.md",
            ])
            .into(),
        4 | 5 => d
            .pick(&[
                " ",
                "  ",
                "see ",
                "text",
                "x",
                "日本",
                "✅",
                "│",
                "⏺ ",
                "  ⎿  ",
                "❯ ",
                "- ",
                "─────",
            ])
            .into(),
        6 => d.pick(&["\r", "\r\n", "\r\n", "\n"]).into(),
        7 | 8 => format!("\x1b[{r};{c}H"),
        9 => format!("\x1b[{}{}", few, d.pick(&["A", "B", "C", "D", "C", "B"])),
        10 => format!("\x1b[{c}G"),
        11 => d
            .pick(&[
                "\x1b[K", "\x1b[1K", "\x1b[2K", "\x1b[J", "\x1b[1J", "\x1b[2J", "\x1b[K",
            ])
            .into(),
        12 => d
            .pick(&[
                "\x1b[31m",
                "\x1b[1m",
                "\x1b[0m",
                "\x1b[m",
                "\x1b[38;5;1m",
                "\x1b[48;2;1;2;3m",
                "\x1b[4:3m",
                "\x1b[22;39m",
                "\x1b[7m",
                "\x1b[95m",
                "\x1b[49m",
            ])
            .into(),
        13 => d
            .pick(&[
                "\x1b]8;;https://example.com\x1b\\",
                "\x1b]8;id=1;file:///tmp/q.md\x1b\\",
                "\x1b]8;;\x1b\\",
                "\x1b]8;;\x1b\\",
            ])
            .into(),
        14 => d
            .pick(&["\x1b[?2026h", "\x1b[?2026l", "\x1b[?2026l"])
            .into(),
        15 => {
            let (a, b) = (1 + d.roll(rows.into()), 1 + d.roll(rows.into()));
            format!(
                "\x1b[{};{}r\x1b[{few}{}\x1b[r",
                a.min(b),
                a.max(b),
                d.pick(&["S", "T"])
            )
        }
        16 => d.pick(&["\x1b7", "\x1b8", "\x1b[s", "\x1b[u"]).into(),
        17 => "/tmp/long/".repeat(few) + "name.md",
        18 => d
            .pick(&[
                "\u{fffd}",
                "👩\u{200d}💻",
                "☎\u{fe0f}",
                "\u{200b}",
                "🇫🇷",
                "\u{301}",
                "\u{85}",
            ])
            .into(),
        19 => format!(
            "\x1b[{few}{}",
            d.pick(&["P", "@", "X", "b", "L", "M", "E", "F", "d", "e", "a", "`"])
        ),
        20 => d
            .pick(&[
                "\x1bD", "\x1bE", "\x1bM", "\x1bH", "\x08", "\x0b", "\x0c", "\x1b#8",
            ])
            .into(),
        21 => d
            .pick(&["\t", "\x1b[Z", "\x1b[2I", "\x1b[2Z", "\x1b[3g", "\x1b[g"])
            .into(),
        22 => {
            let (a, b) = (1 + d.roll(rows.into()), 1 + d.roll(rows.into()));
            format!("\x1b[{};{}r", a, b)
        }
        23 => d
            .pick(&["\x1b[r", "\x1b[?6l", "\x1b[?6h", "\x1b[?6l"])
            .into(),
        24 => d
            .pick(&[
                "\x1b[?7l", "\x1b[?7h", "\x1b[?7h", "\x1b[4h", "\x1b[4l", "\x1b[4l",
            ])
            .into(),
        25 => d
            .pick(&["\x1b(0", "\x1b(B", "\x1b(B", "\x0e", "\x0f", "\x1b)0"])
            .into(),
        26 => d
            .pick(&["\x1b[?1049h", "\x1b[?1049l", "\x1bc", "\x1b[!p"])
            .into(),
        27 => d
            .pick(&[
                "\x1b]0;t\x07",
                "\x1b[6n",
                "\x1b[>5u",
                "\x1b[2 q",
                "\x1b[?25l",
            ])
            .into(),
        28 => "0123456789/tmp/".chars().cycle().take(c).collect(),
        _ => format!("\x1b[{r};{c}f"),
    }
}

/// Streams of them, read in pieces as they come. Returns how much of it all was ours.
fn random(seeds: impl IntoIterator<Item = u64>, wild: bool) -> usize {
    let mut ours = 0;
    for seed in seeds {
        let mut d = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let (mut rows, mut cols) = (1 + d.roll(10) as u16, 2 + d.roll(40) as u16);
        let mut b = Both::new(rows, cols);
        let alt = d.roll(3) > 0;
        let mut sent = Vec::new();
        if alt {
            b.read(b"\x1b[?1049h\x1b[H", &String::new);
        }
        for _ in 0..40 {
            let read: String = (0..1 + d.roll(6))
                .map(|_| token(&mut d, rows, cols, wild))
                .collect();
            // Frames don't nest.
            let read = read.replace("\x1b[?2026h", "\x1b[?2026l\x1b[?2026h");
            sent.push(read.clone());
            b.read(read.as_bytes(), &|| {
                let last = sent.len().saturating_sub(30);
                format!("seed {seed}, {rows}x{cols}: {:?}", &sent[last..])
            });
            // The main screen's rows are wrapped anew by a resize, which takes a mark on the last
            // cell of a row that drawing it again takes off.
            if alt && !wild && d.roll(25) == 0 {
                (rows, cols) = (1 + d.roll(10) as u16, 2 + d.roll(40) as u16);
                if b.plain.cuts_wide(cols) {
                    b.read(b"\x1b[2J", &|| format!("seed {seed}: 2J"));
                }
                b.resize(rows, cols);
                sent.push(format!("size {rows} {cols}"));
            }
        }
        ours += b.ours;
    }
    ours
}

/// The kinds of things Claude Code sends, in any order. (The seeds apart found something once.)
#[test]
fn the_screen_is_the_same_whatever_is_sent() {
    let found = [134, 540, 3241, 157_521];
    assert!(random((1..300).chain(found), false) > 100_000);
}

/// And what it doesn't.
#[test]
fn the_screen_is_the_same_whatever_else_is_sent() {
    let found = [
        1270, 1298, 1455, 5453, 6719, 8869, 42_115, 69_313, 130_192, 225_465,
    ];
    assert!(random((1000..1200).chain(found), true) > 20_000);
}
