//! A session's message on the page: its Markdown as rows, whole. Tables keep their columns, code its
//! spaces, and a path is told by what the message calls it.

use std::sync::LazyLock;

use ratatui::text::Span;
use regex::Regex;
use unicode_width::UnicodeWidthStr;

use super::super::ui::{grey, wrap_code};

type Row = Vec<Span<'static>>;

/// Between two columns of a table.
const BETWEEN: usize = 2;
/// No column gets narrower to make room.
const COLUMN: usize = 6;

static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!?\[([^\]\n]+)\]\(<?([^)\n]*?)>?\)").expect("it is tested"));
static ITEM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\s*)([-*•+]|\d{1,3}[.)])\s+(.*)$").expect("it is tested"));

/// `text` in rows of at most `room`.
pub fn rows(text: &str, room: usize) -> Vec<Row> {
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
                out.extend(chopped(&line, room));
            }
            continue;
        }
        if fence.is_some() {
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
            let mut all = vec![cells(start)];
            while let Some(more) = lines.next_if(|l| l.trim_start().starts_with('|')) {
                all.push(cells(&more.replace(char::is_control, " ")));
            }
            table(all, room, &mut out);
            continue;
        }
        if start.starts_with('#') {
            let title = start.trim_start_matches('#').trim();
            let title = inline(title).replace('`', "");
            out.extend(wrapped(&format!("`{title}`"), room));
            continue;
        }
        if let Some(said) = start.strip_prefix('>') {
            hanging("  ", "  ", said, room, &mut out);
            continue;
        }
        match ITEM.captures(&line) {
            Some(c) => {
                let (indent, sign) = (c[1].len().min(8), &c[2]);
                let first = format!("{}{sign} ", " ".repeat(indent));
                let then = " ".repeat(first.width());
                hanging(&first, &then, &c[3], room, &mut out);
            }
            None => out.extend(wrapped(&inline(start), room)),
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
    let chars: Vec<char> = line.trim_end().chars().collect();
    if chars.is_empty() {
        return vec![Vec::new()];
    }
    let part = |p: &[char]| vec![Span::raw(p.iter().collect::<String>())];
    chars.chunks(room).map(part).collect()
}

/// A line without the marks that [`wrap_code`] doesn't know: what is strong is in backticks, and a
/// link is what it is called, with its address where that is on the web.
fn inline(line: &str) -> String {
    let line = LINK.replace_all(line, |c: &regex::Captures| {
        let (label, to) = (&c[1], &c[2]);
        match to.starts_with("http") && label.trim_matches('`') != to {
            true => format!("{label} ({to})"),
            false => label.to_owned(),
        }
    });
    let line = line.replace("**", "`");
    match line.matches('`').count() % 2 {
        0 => line,
        _ => line.replace('`', ""),
    }
}

fn wrapped(line: &str, room: usize) -> Vec<Row> {
    let rows = wrap_code(line, room);
    rows.into_iter().map(|l| l.spans).collect()
}

fn hanging(first: &str, then: &str, line: &str, room: usize, out: &mut Vec<Row>) {
    let rows = wrapped(&inline(line), room.saturating_sub(first.width()).max(1));
    for (i, r) in rows.into_iter().enumerate() {
        let lead = if i == 0 { first } else { then };
        out.push([vec![Span::raw(lead.to_owned())], r].concat());
    }
}

/// The cells of a table's line.
fn cells(line: &str) -> Vec<String> {
    let line = line.trim().trim_start_matches('|').replace("\\|", "\u{0}");
    let line = line.strip_suffix('|').unwrap_or(&line);
    let one = |c: &str| inline(c.trim()).replace('\u{0}', "|");
    line.split('|').map(one).collect()
}

fn table(mut all: Vec<Vec<String>>, room: usize, out: &mut Vec<Row>) {
    let under = |r: &Vec<String>| {
        r.iter()
            .all(|c| !c.is_empty() && c.chars().all(|c| matches!(c, '-' | ':' | ' ')))
    };
    let headed = all.get(1).is_some_and(under);
    all.retain(|r| !under(r));
    let columns = all.iter().map(Vec::len).max().unwrap_or(0);
    let wide = |c: &String| c.replace('`', "").width();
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
            out.extend(wrapped(&r.join(" · "), room));
        }
        return;
    }
    for (n, r) in all.iter().enumerate() {
        let cells = widths.iter().enumerate();
        let cells = cells.map(|(i, w)| wrapped(r.get(i).map_or("", |c| c), *w));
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
                row.iter_mut().for_each(|s| s.style = grey());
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
    use super::*;

    /// The same as plain text.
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
