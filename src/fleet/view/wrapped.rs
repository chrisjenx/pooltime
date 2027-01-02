//! File references in rows of a screen, including ones broken over several rows.
//!
//! Claude Code wraps text itself: it moves a word that doesn't fit to the next row, and breaks
//! only a word longer than a whole row, at the right edge of its text. So the end of one row and
//! the start of the next are taken for one broken word only when ([`joint`]):
//!
//! - the first ends exactly at the right edge of the text it is in ([`Screen::margin`]: that
//!   differs between an answer, a message, a tool's output, the prompt, a table's cell and a
//!   question), and no row of the same block runs further;
//! - the next row starts where that text wraps to: under the text after any bullet or marker
//!   (in a question, under the bullet), or under the `(` of a tool call;
//! - the two together are longer than a row, or the word would have moved down whole.
//!
//! What such a word then links to is [`broken_ref`]'s to say; where two readings are left, it
//! is not linked: no link is better than one to the wrong file.

use unicode_width::UnicodeWidthChar;

use super::links::{file_ref, is_stop, named_ext, starts_abs, starts_ref, Found, Target};

/// What stands in for a cell no reference may use: no path holds it, and it is no blank.
pub const FENCE: &str = "\0";

/// The most columns Claude Code leaves free at the end of a full line (a tool's output).
const WEB_MARGIN: u16 = 5;

/// The columns Claude Code leaves free on both sides of the box it asks a question in
/// (`AskUserQuestion`; 2.1.358): its text stands behind a `│` in this column.
const ASK_MARGIN: u16 = 2;

/// One row of a screen, cell by cell.
#[derive(Default)]
pub struct Row {
    text: String,
    cells: Vec<Cell>,
    parts: Vec<Part>,
    /// The terminal itself went on to the next row in the middle of this one's text.
    wrapped: bool,
    head: Head,
}

/// What a row starts, by its first sign.
#[derive(Clone, Copy, Default, PartialEq)]
enum Head {
    #[default]
    None,
    /// `❯`: the user's message, or the prompt.
    User,
    /// `⎿`: what a tool gave back.
    Output,
    /// `⏺` and the like: an answer, a tool call, a status line.
    Other,
    /// A line across the screen.
    Rule,
}

#[derive(Clone, Copy)]
struct Cell {
    byte: usize,
    col: u16,
    width: u16,
}

impl Row {
    /// Add the next cell; an empty one is blank.
    pub fn push(&mut self, text: &str, width: u16) {
        let col = self.width();
        self.cells.push(Cell {
            byte: self.text.len(),
            col,
            width,
        });
        self.text.push_str(match text {
            "" | "\u{a0}" => " ",
            t => t,
        });
    }

    /// All its cells are there: work out what it is, on a screen `cols` wide.
    pub fn finish(&mut self, cols: u16, wrapped: bool) {
        self.wrapped = wrapped;
        self.parts = self.find_parts(cols);
        self.head = match self.text.trim_start().chars().next() {
            Some('❯') => Head::User,
            Some('⎿') => Head::Output,
            Some('⏺' | '●' | '✻' | '✳' | '✶' | '✽' | '✢' | '·') => Head::Other,
            Some('─' | '╌') => Head::Rule,
            _ => Head::None,
        };
    }

    /// A row holding `line`, in a box `cols` wide.
    pub fn of(line: &str, cols: u16) -> Row {
        let mut row = Row::default();
        for c in line.chars() {
            match c.width().unwrap_or(0) {
                0 if !row.cells.is_empty() => row.text.push(c),
                0 => {}
                w => row.push(c.encode_utf8(&mut [0; 4]), w as u16),
            }
        }
        row.finish(cols, false);
        row
    }

    /// The web address in its text at column `col`. None when it may go on in the next row (it
    /// ends near the edge of the screen, or of its table's column) or was cut short: half an
    /// address opens the wrong page.
    pub fn web_url_at(&self, col: u16) -> Option<&str> {
        let at = |c: &Cell| (c.col..c.col + c.width).contains(&col);
        let i = self.cells.iter().position(at)?;
        let part = self.parts.iter().find(|p| (p.first..p.end).contains(&i))?;
        let stop = |i: &usize| matches!(self.cell(*i), " " | FENCE | "<" | ">" | "\"" | "`");
        if stop(&i) {
            return None;
        }
        let from = (part.first..i)
            .rev()
            .find(stop)
            .map_or(part.first, |s| s + 1);
        let to = (i..part.end).find(stop).unwrap_or(part.end);
        let word = self.slice(from, to);
        let click = self.cells[i].byte - self.cells[from].byte;
        // Each address in the word: `[https://a](https://b)`, `https://a,https://b`. One inside
        // another (`https://a/?to=https://b`) is part of it.
        let starts = |i: &usize| {
            let rest = &word.as_bytes()[*i..];
            (rest.starts_with(b"https://") || rest.starts_with(b"http://"))
                && (*i == 0 || b"([{,;|'*_".contains(&word.as_bytes()[*i - 1]))
        };
        let start = (0..=click).rev().find(starts)?;
        let end = (start + 1..word.len()).find(starts).unwrap_or(word.len());
        let mut url = &word[start..end];
        // The text around it goes on in the same word: `get('https://a').json()`, `[https://a](b)`.
        let close = if word[..start].ends_with('\'') {
            "'"
        } else {
            "]("
        };
        url = url.split_once(close).map_or(url, |(u, _)| u);
        loop {
            let cut = url.trim_end_matches(|c| ".,;:!?'*_[]({}|".contains(c));
            // A `)` is the text's own unless the address opened it.
            let cut = match cut.strip_suffix(')') {
                Some(c) if cut.matches(')').count() > cut.matches('(').count() => c,
                _ => cut,
            };
            if cut.len() == url.len() {
                break;
            }
            url = cut;
        }
        let last = self.cells[to - 1];
        let whole = last.col + last.width + WEB_MARGIN < part.right && !url.contains('…');
        let named = url
            .split_once("://")
            .is_some_and(|(_, host)| !host.is_empty());
        (whole && named && click < start + url.len()).then_some(url)
    }

    /// The column its text starts in, and that text.
    fn start(&self) -> Option<(u16, &str)> {
        let i = (0..self.cells.len()).find(|&i| !self.blank(i))?;
        Some((
            self.cells[i].col,
            self.text[self.cells[i].byte..].trim_end(),
        ))
    }

    /// The first row in a question's box, under its line: `Ask · Merge` or `Ask  Merge   Submit`.
    fn is_ask_title(&self) -> bool {
        self.start().is_some_and(|(col, t)| {
            let rest = t.strip_prefix("Ask");
            col == ASK_MARGIN && rest.is_some_and(|r| r.starts_with("  ") || r.starts_with(" ·"))
        })
    }

    /// The option chosen in a question's box: `❯ 1. Merge`.
    fn is_ask_choice(&self) -> bool {
        self.head == Head::User
            && self.start().is_some_and(|(col, t)| {
                let option = t.strip_prefix("❯ ").and_then(|o| o.split_once(". "));
                col == ASK_MARGIN && option.is_some_and(|(n, _)| is_number(n))
            })
    }

    /// An option in a question's box, chosen or not: `2. Wait`.
    fn is_ask_option(&self) -> bool {
        self.is_ask_choice()
            || self.start().is_some_and(|(col, t)| {
                let number = t.split_once(". ").is_some_and(|(n, _)| is_number(n));
                col == 2 * ASK_MARGIN && number
            })
    }

    /// The last row in a question's box: the keys it takes.
    fn is_ask_keys(&self) -> bool {
        self.start().is_some_and(|(col, t)| {
            col == ASK_MARGIN && t.starts_with("↑/↓ to navigate · ") && t.ends_with("esc to cancel")
        })
    }

    fn width(&self) -> u16 {
        self.cells.last().map_or(0, |c| c.col + c.width)
    }

    fn cell(&self, i: usize) -> &str {
        let end = self.cells.get(i + 1).map_or(self.text.len(), |c| c.byte);
        &self.text[self.cells[i].byte..end]
    }

    fn blank(&self, i: usize) -> bool {
        self.cell(i) == " "
    }

    /// The text of cells `from..to`.
    fn slice(&self, from: usize, to: usize) -> &str {
        let at = |i: usize| self.cells.get(i).map_or(self.text.len(), |c| c.byte);
        &self.text[at(from)..at(to)]
    }

    /// Its text between vertical borders (a table's cells, a box, a quote's bar), blank parts
    /// left out.
    fn find_parts(&self, cols: u16) -> Vec<Part> {
        let mut out = Vec::new();
        let mut start = 0;
        for i in 0..=self.cells.len() {
            let border =
                i < self.cells.len() && matches!(self.cell(i), "│" | "┃" | "║" | "▎" | "▌" | "▏");
            if i < self.cells.len() && !border {
                continue;
            }
            if let Some(first) = (start..i).find(|&c| !self.blank(c)) {
                let last = (first..i).rfind(|&c| !self.blank(c)).unwrap_or(first);
                out.push(Part {
                    left: self.cells[start].col,
                    right: if border { self.cells[i].col } else { cols },
                    bordered: border,
                    barred: start > 0 && self.cell(start - 1) == "│",
                    first,
                    end: last + 1,
                    first_col: self.cells[first].col,
                    end_col: self.cells[last].col + self.cells[last].width,
                });
            }
            start = i + 1;
        }
        out
    }

    /// The word (up to blanks) from cell `i` on, as cells `i..`.
    fn word_from(&self, i: usize, end: usize) -> usize {
        (i..end).find(|&c| self.blank(c)).unwrap_or(end)
    }

    fn word_to(&self, end: usize, first: usize) -> usize {
        (first..end)
            .rev()
            .find(|&c| self.blank(c))
            .map_or(first, |c| c + 1)
    }
}

/// The text of a row between two borders: `first..end` are its cells.
#[derive(Clone, Copy, Debug)]
struct Part {
    left: u16,
    right: u16,
    /// A border on its right, and one (not a quote's bar) on its left.
    bordered: bool,
    barred: bool,
    first: usize,
    end: usize,
    first_col: u16,
    end_col: u16,
}

impl Part {
    fn same_column(&self, o: &Part) -> bool {
        (self.left, self.right, self.bordered) == (o.left, o.right, o.bordered)
    }
}

/// A bullet or other sign before a row's text (`-`, `⏺`, `⎿`, `❯`).
fn is_sign(word: &str) -> bool {
    word.chars().count() <= 2
        && !word
            .chars()
            .any(|c| c.is_alphanumeric() || "/~._\"'`([<\0".contains(c))
}

fn is_number(word: &str) -> bool {
    let n = word.trim_end_matches(['.', ')']);
    !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit())
}

/// The cells of `p` its text may start at: after its signs, and at or after a number (a list's,
/// or a line's).
fn text_starts(row: &Row, p: &Part) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = p.first;
    while i < p.end {
        let end = row.word_from(i, p.end);
        let word = row.slice(i, end);
        let next = (end..p.end).find(|&c| !row.blank(c));
        match next {
            Some(n) if is_sign(word) => i = n,
            Some(n) if is_number(word) => {
                out.push(i);
                i = n;
            }
            _ => {
                out.push(i);
                break;
            }
        }
    }
    out
}

/// How the end of one row and the start of the next go together.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Joint {
    /// They don't.
    Apart,
    /// They are one word, broken at the edge.
    Broken,
    /// The first may well be cut there, but the next row doesn't start where it should.
    Unsure,
}

struct Screen<'a> {
    rows: &'a [Row],
    /// Whether each row is in the box of a question ([`in_question`]).
    asks: Vec<Option<bool>>,
    /// The rows are a session's screen, not a box of the view's own.
    session: bool,
}

/// Whether each row is in the box of a question: under its title; or, where that is scrolled off
/// the top, over its keys, the last row of the screen, or behind its bar right over the options,
/// one of them chosen. None where only the start of what it is in could tell. An answer can quote a menu, so the chosen
/// option alone says nothing of the rows without a bar.
fn in_question(rows: &[Row]) -> Vec<Option<bool>> {
    let mut asks = vec![None; rows.len()];
    let mut now = None;
    // Where the first thing starts that is known.
    let mut known = rows.len();
    for (r, row) in rows.iter().enumerate() {
        let left = || row.start().is_some_and(|(col, _)| col == 0);
        let starts = match row.head {
            Head::Rule => Some(rows.get(r + 1).is_some_and(Row::is_ask_title)),
            Head::Output => Some(false),
            Head::User | Head::Other if left() => Some(false),
            _ => None,
        };
        asks[r] = starts.or(now);
        // At the top it may be the last message, which stays over scrolled text.
        if starts.is_some() && !(r == 0 && row.head == Head::User) {
            known = known.min(r);
            now = starts;
        }
    }
    let end = rows.iter().rposition(|r| !r.parts.is_empty());
    let keys = known == rows.len() && end.is_some_and(|r| rows[r].is_ask_keys());
    if keys {
        asks.iter_mut().for_each(|a| *a = a.or(Some(true)));
    }
    let choice = rows[..known].iter().rposition(Row::is_ask_choice);
    for r in (0..choice.unwrap_or(0)).rev() {
        // The options stand right under the question, whose empty rows have the bar too.
        let Some((col, text)) = rows[r].start() else {
            break;
        };
        if asks[r].is_none() && col == ASK_MARGIN && text.starts_with('│') {
            asks[r] = Some(true);
        }
    }
    asks
}

/// How far from the right edge a text's rows end when they are full.
struct Margin {
    is: &'static [u16],
    /// It may be one of these too: what the text is part of isn't on screen.
    may_be: &'static [u16],
}

impl Screen<'_> {
    fn part_below(&self, r: usize, p: &Part) -> Option<usize> {
        self.rows
            .get(r + 1)?
            .parts
            .iter()
            .position(|q| q.same_column(p))
    }

    /// The right margin of the text `p` in row `r` is part of, as recorded from Claude Code
    /// 2.1 at widths from 60 to 140: none in answers, lists, quotes, code and tool calls; 1 in the
    /// user's messages, in a table's cells (a blank before the border) and in the command a
    /// permission question shows; 2 in the prompt and in all of a question; 5 in a tool's output,
    /// or none in its errors.
    fn margin(&self, r: usize, p: &Part) -> Margin {
        let sure = |is| Margin { is, may_be: &[] };
        if !self.session {
            return sure(&[0]);
        }
        if p.bordered {
            return sure(&[1]);
        }
        let asks = self.asks[r];
        if asks == Some(true) {
            return sure(&[ASK_MARGIN]);
        }
        let behind_bar = p.barred && self.rows[r].start().is_some_and(|(c, _)| c == ASK_MARGIN);
        if asks.is_none() && behind_bar {
            // A question, or a drawing in an answer.
            return Margin {
                is: &[],
                may_be: &[0, 1, ASK_MARGIN],
            };
        }
        if asks.is_none() && self.rows[r].is_ask_option() {
            // An option, or a list's item in an answer: only that one runs to the edge.
            return Margin {
                is: &[0],
                may_be: &[1, ASK_MARGIN],
            };
        }
        if p.barred {
            return sure(&[1]);
        }
        for q in (0..=r).rev() {
            match self.rows[q].head {
                Head::None => {}
                // An option of a question, or a menu in an answer.
                Head::User
                    if asks.is_none()
                        && q < r
                        && (self.rows[q].is_ask_choice() || p.first_col >= 5) =>
                {
                    return Margin {
                        is: &[],
                        may_be: &[0, 1, ASK_MARGIN],
                    }
                }
                Head::User => {
                    let prompt = q > 0 && self.rows[q - 1].head == Head::Rule;
                    return sure(if prompt { &[2] } else { &[1] });
                }
                Head::Output if q == r || p.first_col >= 5 => return sure(&[0, 5]),
                Head::Output => {}
                Head::Other => return sure(&[0]),
                // A long prompt scrolled inside, or a question.
                Head::Rule => {
                    return Margin {
                        is: &[0],
                        may_be: &[2],
                    }
                }
            }
        }
        Margin {
            is: &[0],
            may_be: if p.first_col >= 5 {
                &[1, ASK_MARGIN, 5]
            } else {
                &[1]
            },
        }
    }

    /// Whether the text of `p` in row `r` ends where a full row does, `next` the width of what
    /// would have come next (a wide character that doesn't fit leaves a column free); Unsure when
    /// that isn't known.
    fn full(&self, r: usize, p: &Part, next: u16) -> Joint {
        let free = p.right.saturating_sub(p.end_col);
        if free > 6 {
            return Joint::Apart;
        }
        let margin = self.margin(r, p);
        let fits = |m: &&[u16]| m.iter().any(|&m| (m..m + next.max(1)).contains(&free));
        if fits(&margin.is) {
            Joint::Broken
        } else if fits(&margin.may_be) {
            Joint::Unsure
        } else {
            Joint::Apart
        }
    }

    /// Whether a row of the block that `a` (in row `r`) and `b` below it are in runs past
    /// `edge`: then that is not where its text wraps.
    fn runs_past(&self, r: usize, a: &Part, b: &Part, edge: u16) -> bool {
        let text = |r: usize, p: &Part| {
            text_starts(&self.rows[r], p)
                .last()
                .map(|&i| self.rows[r].cells[i].col)
        };
        let block = text(r, a);
        let in_block = |r: usize, p: &Part| text(r, p) == block;
        let up = (0..r).rev().map_while(|q| {
            let p = self.rows[q].parts.iter().find(|p| p.same_column(a))?;
            in_block(q, p).then_some(p)
        });
        let down = (r + 1..self.rows.len()).map_while(|q| {
            let p = self.rows[q].parts.iter().find(|p| p.same_column(a))?;
            (p.first_col == b.first_col).then_some(p)
        });
        up.chain(down).any(|p| p.end_col > edge)
    }

    fn joint(&self, r: usize, a: &Part, b: &Part) -> Joint {
        let (ra, rb) = (&self.rows[r], &self.rows[r + 1]);
        let word_a = ra.word_to(a.end, a.first);
        let word_b_end = rb.word_from(b.first, b.end);
        // A rule or border, text cut with `…`, or someone else's link: nothing goes on.
        let solid = |s: &str| {
            !s.chars()
                .any(|c| matches!(c, '\u{2500}'..='\u{259f}' | '…' | '\0'))
        };
        if !solid(ra.cell(a.end - 1)) || !solid(rb.cell(b.first)) {
            return Joint::Apart;
        }
        if ra.wrapped && !a.bordered && a.end_col >= a.right && b.first_col == b.left {
            return Joint::Broken;
        }
        let full = self.full(r, a, rb.cells[b.first].width);
        if full == Joint::Apart {
            return Joint::Apart;
        }
        if word_b_end < b.end && is_sign(rb.slice(b.first, word_b_end)) {
            return Joint::Apart; // A new item.
        }
        let starts = text_starts(ra, a);
        let word = ra.slice(word_a, a.end).as_bytes();
        // No path, unless the row before began it.
        if !word.contains(&b'/') && word_a != a.first && !starts.contains(&word_a) {
            return Joint::Apart;
        }
        // Wrapped text is as wide as from where it goes on to the edge; a word that would fit
        // there is never broken.
        let from = ra.cells[word_a].col.max(b.first_col);
        let width = a.end_col.saturating_sub(b.first_col);
        let len_a = a.end_col.saturating_sub(from);
        let last = &rb.cells[word_b_end - 1];
        let len_b = last.col + last.width - b.first_col;
        if len_a + len_b <= width {
            return Joint::Apart;
        }
        // A wide character that didn't fit leaves a column free.
        let edge = a.end_col + rb.cells[b.first].width - 1;
        if self.runs_past(r, a, b, edge) {
            return Joint::Apart;
        }
        let under = starts
            .into_iter()
            .chain([word_a])
            .chain((a.first + 1..a.end).filter(|&i| ra.cell(i) == "(" && !ra.blank(i - 1)))
            // A question's text is drawn as it was written: a list's item goes on at the edge.
            .chain((self.asks[r] == Some(true)).then_some(a.first))
            .any(|i| ra.cells[i].col == b.first_col);
        if under && full == Joint::Broken {
            Joint::Broken
        } else if word.contains(&b'/') && !named_ext(ext_of(word), false) {
            Joint::Unsure
        } else {
            Joint::Apart
        }
    }
}

/// A file reference on screen.
#[derive(Debug, PartialEq)]
pub struct Ref {
    /// Where it is: (row, first column, column after its last), one for each row.
    pub at: Vec<(usize, u16, u16)>,
    /// Its text, put back together.
    pub text: String,
    pub url: String,
}

/// The text and URL of the link of ours that all the cells (row, from, to) carry already.
pub type Kept<'a> = &'a dyn Fn(&[(usize, u16, u16)]) -> Option<(String, String)>;

/// The rows (first, last) whose references may change when the rows `first..=last` do: those
/// they may be broken over, and those whose margin depends on them.
pub fn around(rows: &[Row], first: usize, last: usize) -> (usize, usize) {
    let blank = |r: usize| rows[r].parts.is_empty();
    let from = (0..first).rev().find(|&r| blank(r)).map_or(0, |r| r + 1);
    let mut to = last;
    while to + 1 < rows.len() {
        let next = rows[to + 1].head;
        // A `❯` is the prompt or a message by the row above it.
        if next == Head::None || (to == last && next == Head::User) || to < 1 {
            to += 1;
        } else {
            break;
        }
    }
    (from, to)
}

/// The file references in the rows `first..=last` of `rows` (a session's screen, or a box of the
/// view's own, which wraps at its full width). A session's rows are a window on a longer text,
/// which may start in the middle of a word; `kept` then says what its rest was linked to while
/// all of it showed.
pub fn refs(
    rows: &[Row],
    (first, last): (usize, usize),
    session: bool,
    target: &Target,
    kept: Kept,
) -> Vec<Ref> {
    let asks = match session {
        true => in_question(rows),
        false => vec![Some(false); rows.len()],
    };
    let screen = Screen {
        rows,
        asks,
        session,
    };
    // Whether each part is the rest of the one above it, or may be.
    let mut above: Vec<Vec<Joint>> = rows
        .iter()
        .map(|r| vec![Joint::Apart; r.parts.len()])
        .collect();
    for r in first..last {
        for a in &rows[r].parts {
            if let Some(k) = screen.part_below(r, a) {
                above[r + 1][k] = screen.joint(r, a, &rows[r + 1].parts[k]);
            }
        }
    }
    // Claude Code keeps the last message in view above scrolled text, as `❯ …`.
    let pinned = rows.first().is_some_and(|r| r.head == Head::User);
    let mut out = Vec::new();
    for r in first..=last {
        for (k, part) in rows[r].parts.iter().enumerate() {
            if above[r][k] == Joint::Broken {
                continue; // Taken with the row it goes on from.
            }
            let mut text = Text::default();
            text.add(r, &rows[r], part);
            let (mut r2, mut end) = (r, *part);
            while let Some(k2) = screen.part_below(r2, &end) {
                if above[r2 + 1][k2] != Joint::Broken {
                    break;
                }
                r2 += 1;
                end = rows[r2].parts[k2];
                text.add(r2, &rows[r2], &end);
            }
            let below = || {
                let mut text = String::new();
                let (mut r, mut p) = (r2, end);
                while let Some(k) = screen.part_below(r, &p).filter(|_| r < r2 + 4) {
                    // Only a full row can go on in the middle of a word.
                    if screen.full(r, &p, 1) == Joint::Apart {
                        text.push(' ');
                    }
                    r += 1;
                    p = rows[r].parts[k];
                    text.push_str(rows[r].slice(p.first, p.end));
                }
                text
            };
            let clipped = session && (r == 0 || (r == 1 && pinned));
            text.refs(
                clipped || above[r][k] == Joint::Unsure,
                screen.full(r2, &end, 1) != Joint::Apart,
                target,
                kept,
                &below,
                &mut out,
            );
        }
    }
    out
}

/// Text put back together from the rows it was broken over.
#[derive(Default)]
struct Text {
    text: String,
    /// Each cell's first byte in `text`, and where it is on screen: (row, column, next column).
    cells: Vec<(usize, usize, u16, u16)>,
    /// Where a new row starts, in `text`.
    breaks: Vec<usize>,
}

impl Text {
    fn add(&mut self, r: usize, row: &Row, p: &Part) {
        if !self.text.is_empty() {
            self.breaks.push(self.text.len());
        }
        for i in p.first..p.end {
            let c = row.cells[i];
            self.cells
                .push((self.text.len(), r, c.col, c.col + c.width));
            self.text.push_str(row.cell(i));
        }
    }

    /// Where the bytes `from..to` are on screen.
    fn at(&self, from: usize, to: usize) -> Vec<(usize, u16, u16)> {
        let mut out: Vec<(usize, u16, u16)> = Vec::new();
        for &(byte, r, a, b) in &self.cells {
            if !(from..to).contains(&byte) {
                continue;
            }
            match out.last_mut() {
                Some(l) if l.0 == r && l.2 == a => l.2 = b,
                _ => out.push((r, a, b)),
            }
        }
        out
    }

    /// Its references. `cut_before`: its first word may be the rest of one not seen;
    /// `at_edge`: its last word runs to the edge, and what follows is not known to go on from it.
    /// `below`: the text of the next rows.
    fn refs(
        &self,
        cut_before: bool,
        at_edge: bool,
        target: &Target,
        kept: Kept,
        below: &dyn Fn() -> String,
        out: &mut Vec<Ref>,
    ) {
        let b = self.text.as_bytes();
        let mut end = b.len();
        let mut i = 0;
        let keep = |from: usize, to: usize, fits: &dyn Fn(&str, &str) -> bool| {
            let at = self.at(from, to);
            let found = kept(&at).filter(|(t, _)| fits(t, &self.text[from..to]));
            found.map(|(text, url)| Ref { at, text, url })
        };
        if cut_before {
            let to = b.iter().position(|&c| is_stop(c)).unwrap_or(b.len());
            if let Some(r) = keep(0, to, &|whole, rest| whole.ends_with(rest)) {
                out.push(r);
                i = to;
            } else if !starts_abs(b) {
                i = to;
            }
        }
        if at_edge {
            let from = b.iter().rposition(|&c| is_stop(c)).map_or(0, |p| p + 1);
            if from >= i && from < b.len() {
                if let Some(r) = keep(from, b.len(), &|whole, start| whole.starts_with(start)) {
                    out.push(r);
                    end = from;
                } else if cut_ext(&b[from..]) {
                    end = from;
                }
            }
        }
        while i < end {
            let mut next = i + 1;
            if starts_ref(b, i, i == 0) {
                let to = (i..b.len()).find(|&j| is_stop(b[j])).unwrap_or(b.len());
                let breaks: Vec<usize> = self
                    .breaks
                    .iter()
                    .filter(|&&x| i < x && x < to)
                    .map(|x| x - i)
                    .collect();
                let word = &b[i..to];
                let found = if breaks.is_empty() {
                    file_ref(word, &target.cwd)
                        .map(|f| (0, f))
                        .into_iter()
                        .collect()
                } else {
                    broken_refs(word, &breaks, &target.cwd)
                };
                for (at, f) in found {
                    let (from, to) = (i + at, i + at + f.len);
                    if names_another(b, (from, to), &f, &target.cwd, below) {
                        next = to;
                        continue;
                    }
                    if let (Some(text), Some(url)) =
                        (self.text.get(from..to), target.url(&f.path, f.line))
                    {
                        out.push(Ref {
                            at: self.at(from, to),
                            text: text.to_owned(),
                            url,
                        });
                        next = to;
                    }
                }
            }
            i = next;
        }
    }
}

/// Whether the file `f` at `from..to` only stands in the name of a Markdown link, drawn as it was
/// written, to something else: `[mail.png](/tmp/shots/mail.png)`. `below` is the text under `b`,
/// where the link may go on.
pub(super) fn names_another(
    b: &[u8],
    (from, to): (usize, usize),
    f: &Found,
    cwd: &str,
    below: &dyn Fn() -> String,
) -> bool {
    let bracket = |c: &u8| matches!(c, b'[' | b']');
    if b[..from].iter().rfind(|c| bracket(c)) != Some(&b'[') {
        return false;
    }
    let rest = [&b[to..], below().as_bytes()].concat();
    let close = rest.iter().position(bracket).unwrap_or(rest.len());
    let Some(address) = rest[close..].strip_prefix(b"](") else {
        return false;
    };
    let Some(end) = address.iter().position(|&c| c == b')') else {
        return true; // It goes on where it can't be seen.
    };
    let address = &address[..end];
    let address = address.strip_prefix(b"<").unwrap_or(address);
    let end = address.iter().position(|c| matches!(c, b'#' | b'?' | b'>'));
    let address = &address[..end.unwrap_or(address.len())];
    if let Some(its) = file_ref(address, cwd) {
        return its.path != f.path;
    }
    // None that can be read: the same place, the same file from the root of its project, or that
    // without its extension.
    let name = &b[from..to];
    let name = &name[..name.iter().position(|&c| c == b':').unwrap_or(name.len())];
    let stem = name.len() - ext_of(name).len() - 1;
    !(address.is_empty() || address.strip_prefix(b"/") == Some(name) || *address == name[..stem])
}

/// Whether `word`, cut at the edge, ends in the start of a usual extension (`shot.p`), which
/// makes it no file of its own.
fn cut_ext(word: &[u8]) -> bool {
    let Some(dot) = word.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let ext = &word[dot + 1..];
    !ext.is_empty() && !named_ext(ext, false) && named_ext(ext, true)
}

/// The reference that all of `s` is, with a usual extension.
fn whole_ref(s: &[u8], cwd: &str) -> Option<Found> {
    file_ref(s, cwd).filter(|f| f.len == s.len() && named_ext(ext_of(s), false))
}

/// The extension in `s`, a reference (any `:LINE` left out).
fn ext_of(s: &[u8]) -> &[u8] {
    let name = &s[s.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1)..];
    let name = &name[..name.iter().position(|&b| b == b':').unwrap_or(name.len())];
    &name[name
        .iter()
        .rposition(|&b| b == b'.')
        .map_or(name.len(), |i| i + 1)..]
}

/// The references (with where they start) in `word`, which rows broke at `breaks`. A path that
/// is whole at a break is its own when a new one starts after it (`…/a.png` over `/Users/…`), or
/// when it ends in a comma or the like; the rest is [`broken_ref`]'s.
fn broken_refs(word: &[u8], breaks: &[usize], cwd: &str) -> Vec<(usize, Found)> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut inner: Vec<usize> = Vec::new();
    for &b in breaks.iter().chain([&word.len()]) {
        let (s, rest) = (&word[from..b], &word[b..]);
        let ended = matches!(s.last(), Some(b',' | b';' | b'!' | b'?'));
        let apart = rest.is_empty()
            || rest.starts_with(b"~/")
            || (starts_abs(rest) && whole_ref(s, cwd).is_some())
            || (ended && whole_ref(&s[..s.len() - 1], cwd).is_some());
        if !apart {
            inner.push(b - from);
            continue;
        }
        let found = if inner.is_empty() {
            file_ref(s, cwd)
        } else {
            broken_ref(s, &inner, cwd)
        };
        out.extend(found.map(|f| (from, f)));
        inner.clear();
        from = b;
    }
    out
}

/// The reference at the start of `s`, which rows broke at `breaks`:
///
/// - nothing up to a break is a whole file name: all of it, if that is one (`…/paywall-so` +
///   `on.png`), unless an absolute path starts at a break;
/// - it is one up to a break, and the rest only finishes its extension or adds to it (`x.js` +
///   `on`, `x.rs` + `:12`, `x.js` + `.map`): all of it;
/// - it is one, and the rest makes no file name with it (`…/a.png` + `shows`): up to there;
/// - it is one, and the rest makes another (`…/a.png` + `b.png`): either could be meant, none.
fn broken_ref(s: &[u8], breaks: &[usize], cwd: &str) -> Option<Found> {
    let all = file_ref(s, cwd).filter(|f| {
        let ext = ext_of(&s[..f.len]);
        // One not usual, itself broken, may be a file's and the start of the next word.
        let at = ext.as_ptr() as usize - s.as_ptr() as usize;
        named_ext(ext, false) || !breaks.iter().any(|&b| at < b && b < at + ext.len())
    });
    let whole = breaks
        .iter()
        .rev()
        .find_map(|&b| whole_ref(&s[..b], cwd).map(|f| (b, f)));
    let Some((b, up_to)) = whole else {
        return all.filter(|_| {
            s[..breaks[0]].contains(&b'/') && !breaks.iter().any(|&b| starts_abs(&s[b..]))
        });
    };
    match all {
        Some(f) if f.len <= b => Some(f),
        Some(f) => {
            let more = &s[b..f.len];
            let adds = matches!(more[0], b'.' | b':');
            (adds || !more.iter().any(|c| matches!(c, b'.' | b'/'))).then_some(f)
        }
        // `x.c` could be the start of an extension not known here.
        None => (ext_of(&s[..b]).len() > 1).then_some(up_to),
    }
}
