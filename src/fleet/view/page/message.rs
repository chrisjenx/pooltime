//! A session's message on the page: its Markdown as rows, whole. Tables keep their columns, code its
//! spaces, and a path is told by what the message calls it.

use std::sync::LazyLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use regex::Regex;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::ui::grey;
use super::links::{self, Files};

type Row = Vec<Span<'static>>;
/// Characters, whether each is strong, and the link on it.
type Text = Vec<(char, bool, Option<u32>)>;

/// Between two columns of a table.
const BETWEEN: usize = 2;
/// No column gets narrower to make room.
const COLUMN: usize = 6;
/// The link of a name that has none: no address has this number.
pub(super) const NONE: u32 = (1 << 24) - 1;

static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^!?\[([^\]\n]{1,500})\]\(<?([^)\n]*?)>?\)").expect("it is tested")
});
/// A link's title: all of it, at the end. A name may have a quote of its own.
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s("[^"]*"|'[^']*')\s*$"#).expect("it is tested"));
static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\s*)([-*•+]|\d{1,3}[.)])\s+(.*)$").expect("it is tested"));

/// `text` in rows of at most `room`, the paths in it linked to `files`.
pub fn rows(text: &str, room: usize, files: &mut Files) -> Vec<Row> {
    let room = room.max(1);
    let mut out: Vec<Row> = Vec::new();
    let mut lines = text.lines().peekable();
    let mut code = None;
    while let Some(line) = lines.next() {
        let line = line.replace('\t', "    ");
        let line = line.replace(char::is_control, " ");
        let start = line.trim_start();
        let fence = ["```", "~~~"].into_iter().find(|f| start.starts_with(f));
        if let Some(open) = code {
            if fence == Some(open) {
                code = None;
            } else {
                let mut rows = chopped(&line, room);
                links::carry(&mut rows, &line, &files.text(&line));
                out.extend(rows);
            }
            continue;
        }
        // Code in a line may have three marks too.
        if fence.is_some() && !start.trim_start_matches('`').contains('`') {
            code = fence;
            continue;
        }
        if start.is_empty() || is_rule(start) {
            // One is enough.
            if out.last().is_some_and(|l| !l.is_empty()) {
                out.push(Vec::new());
            }
            continue;
        }
        if start.starts_with('|') {
            let mut all = vec![cells(start, files)];
            while let Some(more) = lines.next_if(|l| l.trim_start().starts_with('|')) {
                all.push(cells(&more.replace(char::is_control, " "), files));
            }
            table(all, room, &mut out);
            continue;
        }
        // `#7` and `#!/bin/sh` are none.
        let title = start.trim_start_matches('#');
        let marks = start.len() - title.len();
        if (1..=6).contains(&marks) && (title.is_empty() || title.starts_with(' ')) {
            let title = title.trim();
            let mut title = inline(title, files);
            title.iter_mut().for_each(|c| c.1 = true);
            out.extend(wrapped(&title, room));
            continue;
        }
        if let Some(said) = start.strip_prefix('>') {
            hanging(("  ", "  "), inline(said, files), room, &mut out);
            continue;
        }
        match ITEM.captures(&line) {
            Some(c) => {
                let (indent, sign) = (c[1].len().min(8), &c[2]);
                let first = format!("{}{sign} ", " ".repeat(indent));
                let then = " ".repeat(first.width());
                hanging((&first, &then), inline(&c[3], files), room, &mut out);
            }
            None => out.extend(wrapped(&inline(start, files), room)),
        }
    }
    while out.last().is_some_and(Vec::is_empty) {
        out.pop();
    }
    out
}

fn is_rule(line: &str) -> bool {
    let bare: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    bare.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|r| bare.chars().all(|c| c == *r))
}

/// A line of code: every character of it.
fn chopped(line: &str, room: usize) -> Vec<Row> {
    let mut out = vec![String::new()];
    let mut used = 0;
    for c in line.trim_end().chars() {
        let wide = c.width().unwrap_or(0);
        if used + wide > room && used > 0 {
            out.push(String::new());
            used = 0;
        }
        out.last_mut().expect("one is there").push(c);
        used += wide;
    }
    let one = |l: String| match l.is_empty() {
        true => Vec::new(),
        false => vec![Span::raw(l)],
    };
    out.into_iter().map(one).collect()
}

/// A line without its marks: code and what is between two `**` is strong, and a link is what it is
/// called, with its address where that is on the web. What only looks like a mark stays.
fn inline(line: &str, files: &mut Files) -> Text {
    let mut out = Text::new();
    marked(line, false, files, &mut out);
    let text: String = out.iter().map(|c| c.0).collect();
    for (at, n) in files.text(&text) {
        // A name that stands for an address keeps that.
        if out[at.clone()].iter().all(|c| c.2.is_none()) {
            out[at].iter_mut().for_each(|c| c.2 = Some(n));
        }
    }
    // What was only there to keep a name from being taken for a path.
    out.iter_mut()
        .filter(|c| c.2 == Some(NONE))
        .for_each(|c| c.2 = None);
    out
}

fn marked(line: &str, strong: bool, files: &mut Files, out: &mut Text) {
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let before = out.last().map(|c| c.0);
        if c == '`' {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            let (mark, inside) = rest.split_at(ticks);
            if let Some((code, after)) = inside.split_once(mark) {
                out.extend(code.chars().map(|c| (c, true, None)));
                rest = after;
                continue;
            }
            out.extend(mark.chars().map(|c| (c, strong, None)));
            rest = inside;
            continue;
        }
        if let Some((inside, after)) = rest.strip_prefix("**").and_then(|r| bold(before, r)) {
            marked(inside, true, files, out);
            rest = after;
            continue;
        }
        if let Some(l) = LINK.captures(rest).filter(|_| matches!(c, '[' | '!')) {
            let (label, to) = (&l[1], &l[2]);
            let from = out.len();
            marked(label, strong, files, out);
            let web = to.starts_with("http");
            // The name stands for the address, and is no path of its own: it opens the file
            // there, if that is one.
            // Not where the address was cut at a bracket of its own, or goes on to a title.
            let titled = TITLE.find(to).map_or(to.len(), |t| t.start());
            let file = to[..titled].trim_end().trim_end_matches('>');
            let cut = file.matches('(').count() != file.matches(')').count();
            let link = files.address(file).filter(|_| !web && !cut).unwrap_or(NONE);
            out[from..].iter_mut().for_each(|c| c.2 = Some(link));
            if web && label.trim_matches('`') != to {
                let to = format!(" ({to})");
                out.extend(to.chars().map(|c| (c, strong, None)));
            }
            rest = &rest[l[0].len()..];
            continue;
        }
        out.push((c, strong, None));
        rest = &rest[c.len_utf8()..];
    }
}

/// What is strong at the start of `rest`, behind its `**`, and what follows; `before`: the character
/// before that. None in `2**3` or `src/**/*.rs`.
fn bold(before: Option<char>, rest: &str) -> Option<(&str, &str)> {
    let opens = before.is_none_or(|c| c.is_whitespace() || "([{\"'“‘—–:*_".contains(c));
    // The next `**` that is not in code.
    let mut at = 0;
    let end = loop {
        let left = rest[at..].find(['`', '*']).filter(|_| opens)? + at;
        let here = &rest[left..];
        if here.starts_with("**") {
            break left;
        }
        let ticks = here.len() - here.trim_start_matches('`').len();
        let (mark, code) = here.split_at(ticks);
        at = match code.find(mark).filter(|_| ticks > 0) {
            Some(len) => left + ticks + len + ticks,
            None => left + ticks.max(1),
        };
    };
    let (inside, after) = (&rest[..end], &rest[end + 2..]);
    let edge = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace() && !matches!(c, '*' | '/'));
    let whole = edge(inside.chars().next()) && edge(inside.chars().last());
    whole.then_some((inside, after))
}

fn width(text: &[(char, bool, Option<u32>)]) -> usize {
    text.iter().map(|c| c.0.width().unwrap_or(0)).sum()
}

fn wrapped(text: &[(char, bool, Option<u32>)], room: usize) -> Vec<Row> {
    let mut lines: Vec<Text> = vec![Text::new()];
    let words = text.split(|c| c.0.is_whitespace());
    for word in words.filter(|w| !w.is_empty()) {
        let line = lines.last_mut().expect("one is there");
        let used = width(line);
        if used > 0 && used + 1 + width(word) <= room {
            let strong = line.last().is_some_and(|l| l.1) && word[0].1;
            let link = line
                .last()
                .and_then(|l| l.2)
                .filter(|l| word[0].2 == Some(*l));
            line.push((' ', strong, link));
        } else if used > 0 {
            lines.push(Text::new());
        }
        for c in word {
            let line = lines.last_mut().expect("one is there");
            if !line.is_empty() && width(line) + width(&[*c]) > room {
                lines.push(Text::new());
            }
            lines.last_mut().expect("one is there").push(*c);
        }
    }
    let spans = |l: Text| {
        let runs = l.chunk_by(|a, b| (a.1, a.2) == (b.1, b.2));
        let one = |r: &[(char, bool, Option<u32>)]| {
            let mut style = match r[0].1 {
                true => Style::new().fg(Color::White).add_modifier(Modifier::BOLD),
                false => Style::new(),
            };
            if let Some(n) = r[0].2 {
                style = style.underline_color(links::mark(n));
            }
            Span::styled(r.iter().map(|c| c.0).collect::<String>(), style)
        };
        runs.map(one).collect::<Row>()
    };
    lines.into_iter().map(spans).collect()
}

fn hanging((first, then): (&str, &str), line: Text, room: usize, out: &mut Vec<Row>) {
    let rows = wrapped(&line, room.saturating_sub(first.width()).max(1));
    for (i, r) in rows.into_iter().enumerate() {
        let lead = if i == 0 { first } else { then };
        out.push([vec![Span::raw(lead.to_owned())], r].concat());
    }
}

/// The cells of a table's line.
fn cells(line: &str, files: &mut Files) -> Vec<Text> {
    let line = line.trim().replace("\\|", "\u{0}");
    let line = line.strip_prefix('|').unwrap_or(&line);
    let line = line.strip_suffix('|').unwrap_or(line);
    let one = |c: &str| inline(&c.trim().replace('\u{0}', "|"), files);
    line.split('|').map(one).collect()
}

fn table(mut all: Vec<Vec<Text>>, room: usize, out: &mut Vec<Row>) {
    let under = |r: &Vec<Text>| {
        r.iter()
            .all(|c| !c.is_empty() && c.iter().all(|c| matches!(c.0, '-' | ':' | ' ')))
    };
    let headed = all.get(1).is_some_and(under);
    if headed {
        all.remove(1);
    }
    let columns = all.iter().map(Vec::len).max().unwrap_or(0);
    let wide = |c: &Text| width(c);
    let widest = |i: usize| all.iter().filter_map(|r| r.get(i)).map(wide).max();
    let mut widths: Vec<usize> = (0..columns).map(|i| widest(i).unwrap_or(0)).collect();
    let between = BETWEEN * columns.saturating_sub(1);
    while widths.iter().sum::<usize>() + between > room {
        // The widest gives way.
        match widths.iter_mut().max() {
            Some(w) if *w > COLUMN => *w -= 1,
            _ => break,
        }
    }
    if widths.iter().sum::<usize>() + between > room {
        // Too many columns: a row of it is a line.
        for r in all {
            let between: Text = " · ".chars().map(|c| (c, false, None)).collect();
            out.extend(wrapped(&r.join(&between[..]), room));
        }
        return;
    }
    for (n, r) in all.iter().enumerate() {
        let cells = widths.iter().enumerate();
        let cells = cells.map(|(i, w)| wrapped(r.get(i).map_or(&[], |c| c), *w));
        let cells: Vec<Vec<Row>> = cells.collect();
        for line in 0..cells.iter().map(Vec::len).max().unwrap_or(0) {
            let mut row: Row = Vec::new();
            for (c, w) in cells.iter().zip(&widths) {
                let its = c.get(line).cloned().unwrap_or_default();
                let used: usize = its.iter().map(|s| s.content.width()).sum();
                row.extend(its);
                row.push(Span::raw(" ".repeat(w.saturating_sub(used) + BETWEEN)));
            }
            row.pop();
            if n == 0 && headed {
                // A link's mark stays.
                row.iter_mut().for_each(|s| {
                    s.style = Style {
                        underline_color: s.style.underline_color,
                        ..grey()
                    }
                });
            }
            out.push(row);
        }
    }
}

/// What stands before each row of it, to tell it from the question.
pub fn bar() -> Span<'static> {
    Span::styled("│ ", grey())
}

#[cfg(test)]
mod tests {
    use super::super::super::app::App;
    use super::{Files, Row, UnicodeWidthStr};

    /// The same as plain text.
    fn rows(text: &str, room: usize) -> Vec<Row> {
        let app = App::new(None);
        let mut files = Files {
            app: &app,
            session: None,
            urls: &mut Vec::new(),
        };
        super::rows(text, room, &mut files)
    }

    fn text(text: &str, room: usize) -> String {
        let line = |r: &Row| r.iter().map(|s| s.content.as_ref()).collect::<String>();
        let all: Vec<String> = rows(text, room).iter().map(line).collect();
        all.join("\n")
    }

    #[test]
    fn its_markdown_is_readable() {
        let said = "## The prices\n\nHere is **what** changes, as in [the list](/w/shop/list.md):\n\n\n\
            | Bread | Now | New |\n|---|--:|---|\n| Rye loaf | 4.00 | **4.50** |\n| A \\| B | 3 | `3.20` |\n\n\
            - One that is long enough to go on in the next row\n  1. and in it\n> Sorry!\n---\n\
            ```sh\nif x:\n    y  z\n```\nSee [#7](https://example.com/7) and https://example.com/8";
        let want = "The prices\n\nHere is what changes, as in the\nlist:\n\n\
            Bread     Now   New\nRye loaf  4.00  4.50\nA | B     3     3.20\n\n\
            - One that is long enough to go\n  on in the next row\n  1. and in it\n  Sorry!\n\n\
            if x:\n    y  z\nSee #7 (https://example.com/7)\nand https://example.com/8";
        let got = text(said, 32);
        let got: Vec<&str> = got.lines().map(str::trim_end).collect();
        assert_eq!(got.join("\n"), want);
    }

    #[test]
    fn a_table_has_the_room_there_is() {
        let said =
            "| Name | What it says |\n|---|---|\n| rye | dark and heavy and good for a week |";
        for room in [1, 7, 20, 28, 60] {
            let got = text(said, room);
            assert!(
                got.lines().all(|l| l.trim_end().width() <= room),
                "{room}\n{got}"
            );
            let letters = |t: &str| t.chars().filter(|c| c.is_alphabetic()).count();
            assert_eq!(letters(&got), letters(said), "{room}\n{got}");
        }
        assert_eq!(text(said, 60).lines().count(), 2);
    }

    /// What the owner decides on is never changed: only marks go.
    #[test]
    fn what_only_looks_like_a_mark_stays() {
        for (said, want) in [
            (
                "Run it on `src/**/*.rs` first",
                "Run it on src/**/*.rs first",
            ),
            (
                "It costs 2**3 units, or 2**4",
                "It costs 2**3 units, or 2**4",
            ),
            ("in a/**/b and c/**/d", "in a/**/b and c/**/d"),
            ("`a/**/b` and **`x`**, **so**", "a/**/b and x, so"),
            ("a ` alone, **open", "a ` alone, **open"),
            ("``a ` b``", "a ` b"),
            ("#720 is merged and #7 waits", "#720 is merged and #7 waits"),
            ("#!/bin/sh", "#!/bin/sh"),
            (
                "```npm test``` passes.\nShall I go on?",
                "npm test passes.\nShall I go on?",
            ),
            ("**Use `2**3` here**", "Use 2**3 here"),
            ("**Pass `**kwargs` on**, please", "Pass **kwargs on, please"),
            ("**a *b* c** d", "a *b* c d"),
        ] {
            assert_eq!(text(said, 80), want);
        }
    }

    #[test]
    fn wide_letters_have_their_room() {
        let said = "| 名前 | 値段 |\n|---|---|\n| パン屋のパン | 100 |\n\n`名前`とても長い文章です。もっと長い。\n```\n名前とても長い\n```";
        let got = text(said, 12);
        assert!(got.lines().all(|l| l.trim_end().width() <= 12), "{got}");
        assert_eq!(
            text("| 名前 | x |\n|---|---|\n| ab | y |", 20),
            "名前  x\nab    y"
        );
    }

    #[test]
    fn nothing_odd_breaks_it() {
        for said in [
            "",
            "|",
            "||",
            "```",
            "`open",
            "**",
            "> ",
            "- ",
            "#",
            "|---|",
            "[a](",
            "\u{1b}[31mred",
        ] {
            for room in [0, 1, 5] {
                assert!(!text(said, room).contains('\u{1b}'));
            }
        }
    }
}
