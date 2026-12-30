//! A model of the terminal a session draws on ([`Mirror`]): what each cell holds, how it looks and
//! what it links to, well enough to draw a cell again and change only its link.
//!
//! Drawing a cell in the wrong place spoils the screen, so the model says when it is not sure.
//! It keeps the cells in a [`vt100::Parser`], and every sequence is one of three kinds
//! ([`Mirror::escape`]): one that vt100 and terminals agree on (put right first where vt100 is
//! known to be off), one that changes no cell and moves no cursor, or, anything else, one after
//! which the screen isn't known. What isn't known is held in the cells themselves, so it scrolls
//! with them and goes when they are drawn over or erased.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::num::NonZeroU16;

use unicode_width::UnicodeWidthChar;

/// The look of a cell nobody knows the content of.
const UNKNOWN: u32 = 1;
/// How many looks or links are kept before those no cell has any more are dropped.
const KEEP: usize = 1024;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Pen {
    pub style: u32,
    pub link: u32,
}

impl Pen {
    /// The colours that stand for it in the model: the foreground is the link, the background
    /// the look.
    fn coded(self) -> Vec<u8> {
        let [_, r, g, b] = self.link.to_be_bytes();
        let [_, x, y, z] = self.style.to_be_bytes();
        format!("\x1b[0;38;2;{r};{g};{b};48;2;{x};{y};{z}m").into_bytes()
    }
}

pub fn number(c: vt100::Color) -> u32 {
    match c {
        vt100::Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        _ => 0,
    }
}

/// Values by number, each kept once and only while used; 0 is the first.
pub struct Table<T> {
    all: Vec<Option<T>>,
    at: HashMap<T, u32>,
    free: Vec<u32>,
    /// Drop the unused ones at this many.
    limit: usize,
}

impl<T: Clone + Eq + Hash> Table<T> {
    fn new(fixed: &[T]) -> Table<T> {
        let mut t = Table {
            all: Vec::new(),
            at: HashMap::new(),
            free: Vec::new(),
            limit: KEEP,
        };
        for v in fixed {
            t.id(v.clone());
        }
        t
    }

    pub fn id(&mut self, v: T) -> u32 {
        if let Some(&i) = self.at.get(&v) {
            return i;
        }
        let i = match self.free.pop() {
            Some(i) => i,
            None => {
                self.all.push(None);
                (self.all.len() - 1) as u32
            }
        };
        self.all[i as usize] = Some(v.clone());
        self.at.insert(v, i);
        i
    }

    pub fn get(&self, i: u32) -> Option<&T> {
        self.all.get(i as usize)?.as_ref()
    }

    fn full(&self) -> bool {
        self.at.len() >= self.limit
    }

    fn keep(&mut self, used: &HashSet<u32>) {
        for (i, v) in self.all.iter_mut().enumerate() {
            let i = i as u32;
            if i > UNKNOWN && !used.contains(&i) {
                if let Some(v) = v.take() {
                    self.at.remove(&v);
                    self.free.push(i);
                }
            }
        }
        self.limit = KEEP.max(2 * self.at.len());
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.at.len()
    }
}

/// What a cell links to.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Link {
    None,
    /// The session's own: the sequence that opens it.
    Theirs(Vec<u8>),
    Ours {
        url: String,
        text: String,
        /// Tells references to the same file apart.
        n: usize,
    },
}

/// Modes under which cells land elsewhere than the model has them, or drawing one again would
/// not give the same cell.
#[derive(Clone, Copy, Default)]
struct Modes {
    origin: bool,
    insert: bool,
    margins: bool,
    no_wrap: bool,
    reverse_wrap: bool,
    newline: bool,
    /// Line drawing characters chosen, or shifted to.
    charset: bool,
    shifted: bool,
    /// Which of these are on, or the scroll region, isn't known (until a full reset).
    unsure: bool,
}

impl Modes {
    /// Text and moves go where the model has them.
    fn places_agree(&self) -> bool {
        !(self.origin
            || self.insert
            || self.margins
            || self.no_wrap
            || self.reverse_wrap
            || self.newline
            || self.unsure)
    }
}

/// The cursor's row isn't known, and what was drawn since may be elsewhere.
#[derive(Clone, Copy, Default)]
struct Lost {
    all: bool,
    /// The rows it may be on, one more either way (none: first after last).
    rows: Option<(u16, u16)>,
}

#[derive(Clone, Copy, Default)]
struct Saved {
    pen: Pen,
    pen_known: bool,
    link_known: bool,
    slack: u16,
    modes: Modes,
    /// Not known where that was.
    bad: bool,
}

pub struct Mirror {
    vt: vt100::Parser,
    pen: Pen,
    /// The pen is what the terminal's is: its look, and its link.
    pen_known: bool,
    link_known: bool,
    /// The cursor save of the main and the alternate screen.
    saved: [Saved; 2],
    pub styles: Table<Style>,
    pub links: Table<Link>,
    modes: Modes,
    lost: Option<Lost>,
    /// The cursor's column may be this many off (terminals differ on some characters' width).
    slack: u16,
    /// The scroll region's first and last row.
    region: (u16, u16),
    /// Tab stops were changed.
    tabs: bool,
    last_char: Option<char>,
    /// The cursor is right after a character just drawn.
    after_char: bool,
    /// Rows written to since [`Mirror::take_touched`].
    touched: Vec<bool>,
    written: bool,
}

/// A cell as the model has it.
pub struct CellAt<'a> {
    pub text: &'a str,
    pub width: u16,
    pub pen: Pen,
    /// Its content and place are sure, so it may be drawn again.
    pub sure: bool,
}

impl Mirror {
    pub fn new(rows: NonZeroU16, cols: NonZeroU16) -> Mirror {
        let good = Saved {
            pen_known: true,
            link_known: true,
            ..Saved::default()
        };
        Mirror {
            vt: vt100::Parser::new(rows, cols, 0),
            pen: Pen::default(),
            pen_known: true,
            link_known: true,
            saved: [good; 2],
            styles: Table::new(&[
                Style::default(),
                Style {
                    sealed: true,
                    unknown: true,
                    ..Style::default()
                },
            ]),
            links: Table::new(&[Link::None]),
            modes: Modes::default(),
            lost: None,
            slack: 0,
            region: (0, rows.get() - 1),
            tabs: false,
            last_char: None,
            after_char: false,
            touched: vec![false; rows.get().into()],
            written: false,
        }
    }

    pub fn size(&self) -> (NonZeroU16, NonZeroU16) {
        self.vt.screen().size()
    }

    fn cols(&self) -> u16 {
        self.size().1.get()
    }

    /// The cursor: (row, column), the column past the last when the next character wraps.
    pub fn cursor(&self) -> (u16, u16) {
        self.vt.screen().cursor_position()
    }

    pub fn pen(&self) -> Pen {
        self.pen
    }

    fn pending(&self) -> bool {
        self.cursor().1 >= self.cols()
    }

    /// Whether cells can be drawn now, and the cursor and pen put back.
    pub fn steady(&self) -> bool {
        let m = &self.modes;
        m.places_agree()
            && !m.charset
            && !m.shifted
            && self.lost.is_none()
            && self.slack == 0
            && self.pen_known
            && self.link_known
            && self.cols() > 1
    }

    pub fn cell(&self, row: u16, col: u16) -> Option<CellAt<'_>> {
        let c = self.vt.screen().cell(row, col)?;
        if c.is_wide_continuation() {
            return None;
        }
        let pen = Pen {
            style: number(c.bgcolor()),
            link: number(c.fgcolor()),
        };
        Some(CellAt {
            text: c.contents(),
            width: if c.is_wide() { 2 } else { 1 },
            pen,
            sure: self.styles.get(pen.style).is_some_and(|s| !s.sealed),
        })
    }

    pub fn wrapped(&self, row: u16) -> bool {
        self.vt.screen().row_wrapped(row)
    }

    /// The rows written to since the last call.
    pub fn take_touched(&mut self) -> Vec<bool> {
        let rows = self.touched.len();
        std::mem::replace(&mut self.touched, vec![false; rows])
    }

    pub fn touched(&self) -> bool {
        self.touched.contains(&true)
    }

    fn touch(&mut self, from: u16, to: u16) {
        for r in from..=to {
            if let Some(t) = self.touched.get_mut(usize::from(r)) {
                *t = true;
            }
        }
        if let Some(lost) = self.lost.as_mut() {
            let (a, b) = lost.rows.unwrap_or((from, to));
            lost.rows = Some((a.min(from), b.max(to)));
        }
    }

    fn touch_all(&mut self) {
        self.touched.fill(true);
        if let Some(lost) = self.lost.as_mut() {
            lost.all = true;
        }
    }

    fn code_pen(&mut self) {
        self.vt.process(&self.pen.coded());
    }

    pub fn set_link(&mut self, link: Link) {
        if self.links.full() {
            self.sweep();
        }
        self.pen.link = self.links.id(link);
        self.link_known = true;
        self.code_pen();
    }

    fn set_style(&mut self, change: impl FnOnce(&mut Style)) {
        let old = self.styles.get(self.pen.style).cloned().unwrap_or_default();
        let mut style = old.clone();
        change(&mut style);
        if style != old {
            if self.styles.full() {
                self.sweep();
            }
            self.pen.style = self.styles.id(style);
            self.code_pen();
        }
    }

    /// Text drawn now is not to be drawn again.
    fn seal(&mut self) {
        let sealed =
            self.slack > 0 || self.lost.is_some() || self.modes.charset || self.modes.shifted;
        self.set_style(|s| s.sealed = sealed);
    }

    fn set_slack(&mut self, slack: u16) {
        if slack > self.cols() {
            self.lose_place();
        }
        self.slack = slack.min(self.cols());
        self.seal();
    }

    /// Drop the looks and links that no cell and no pen has any more. (The screen not shown is
    /// forgotten when it comes back.)
    fn sweep(&mut self) {
        let (rows, cols) = self.size();
        let pens = [self.pen, self.saved[0].pen, self.saved[1].pen];
        let mut styles: HashSet<u32> = pens.iter().map(|p| p.style).collect();
        let mut links: HashSet<u32> = pens.iter().map(|p| p.link).collect();
        for r in 0..rows.get() {
            for c in 0..cols.get() {
                if let Some(cell) = self.vt.screen().cell(r, c) {
                    styles.insert(number(cell.bgcolor()));
                    links.insert(number(cell.fgcolor()));
                }
            }
        }
        self.styles.keep(&styles);
        self.links.keep(&links);
    }

    /// `rows` hold something not known; the cursor stays.
    fn forget(&mut self, from: u16, to: u16) {
        self.fill(from, to, 0, self.cols());
    }

    /// The cells `a..b` of the rows `from..=to` hold something not known.
    fn fill(&mut self, from: u16, to: u16, a: u16, b: u16) {
        let (row, col) = self.cursor();
        let pending = self.pending();
        let to = to.min(self.size().0.get() - 1);
        let origin = self.modes.origin;
        if a >= b {
            return;
        }
        let unknown = Pen {
            style: UNKNOWN,
            link: 0,
        };
        let mut s = Vec::new();
        if origin {
            s.extend_from_slice(b"\x1b[?6l");
        }
        s.extend(unknown.coded());
        for r in from..=to {
            s.extend(format!("\x1b[{};{}H", r + 1, a + 1).into_bytes());
            s.extend(vec![b'?'; usize::from(b - a)]);
        }
        let mut row = row;
        if origin {
            s.extend_from_slice(b"\x1b[?6h");
            row = row.saturating_sub(self.region.0);
        }
        s.extend(format!("\x1b[{};{}H", row + 1, col.min(self.cols() - 1) + 1).into_bytes());
        s.extend(self.pen.coded());
        self.vt.process(&s);
        for r in from..=to {
            self.touched[usize::from(r)] = true;
        }
        if pending {
            self.set_slack(self.cols());
        }
    }

    /// Nothing is known until the session places the cursor and draws or erases what it needs.
    fn lose_all(&mut self) {
        self.forget(0, u16::MAX);
        self.lose_place();
    }

    /// The cursor may be on the next row or the one before.
    fn lose_row(&mut self) {
        if self.lost.is_none() {
            self.lost = Some(Lost::default());
        }
        self.seal();
    }

    /// The cursor may be anywhere.
    fn lose_place(&mut self) {
        self.lose_row();
        self.touch_all();
    }

    /// The cursor was placed: what was drawn while it was not known where is forgotten.
    fn found(&mut self) {
        self.slack = 0;
        if let Some(lost) = self.lost.take() {
            if lost.all {
                self.forget(0, u16::MAX);
            } else if let Some((a, b)) = lost.rows {
                self.forget(a.saturating_sub(1), b.saturating_add(1));
            }
        }
        self.seal();
    }

    /// The terminal has another size now, and may have moved its rows and cursor in a way of its
    /// own.
    pub fn resize(&mut self, rows: NonZeroU16, cols: NonZeroU16) {
        if self.size() == (rows, cols) {
            return;
        }
        if !self.written {
            *self = Mirror::new(rows, cols);
            return;
        }
        self.vt.set_size(rows, cols);
        self.touched = vec![true; rows.get().into()];
        self.region = (0, rows.get() - 1);
        self.vt.process(b"\x1b[?6l\x1b[r");
        self.modes.origin = false;
        self.saved.iter_mut().for_each(|s| s.bad = true);
        self.lost = None;
        self.lose_all();
    }

    /// Text and control characters.
    pub fn text(&mut self, text: &[u8]) {
        self.written = true;
        for chunk in text.utf8_chunks() {
            self.chars(chunk.valid());
            if !chunk.invalid().is_empty() {
                // One replacement character, or one for each byte.
                self.stand_in();
                self.set_slack(self.slack + 4);
            }
        }
    }

    fn chars(&mut self, text: &str) {
        let mut from = 0;
        let mut marks = 0;
        for (i, c) in text.char_indices() {
            // Marks of an accented letter: every terminal puts them on the letter, and vt100 has
            // room for some.
            let mark = matches!(c, '\u{300}'..='\u{36f}' | '\u{3099}' | '\u{309a}');
            marks = if mark { marks + 1 } else { 0 };
            let after = if i > from { true } else { self.after_char };
            let width = c.width();
            let plain = (width == Some(1) && c != '\u{fffd}') || (mark && after && marks < 4);
            if plain && !matches!(c, '\u{1f1e6}'..='\u{1f1ff}') {
                continue;
            }
            self.print(&text[from..i]);
            self.after_char &= !c.is_control();
            let end = i + c.len_utf8();
            from = end;
            match c {
                '\r' => {
                    self.vt.process(b"\r");
                    self.set_slack(0);
                }
                '\n' | '\x0b' | '\x0c' => self.line_feed(b"\n"),
                '\x08' => {
                    self.unwrap();
                    self.vt.process(b"\x08");
                }
                '\t' => self.tab(1),
                '\x0e' | '\x0f' => {
                    self.modes.shifted = c == '\x0e';
                    self.seal();
                }
                // Controls of eight bits, to some terminals.
                '\u{80}'..='\u{9f}' => self.lose_all(),
                _ if c.is_control() => {}
                '\u{fffd}' => self.stand_in(),
                _ if width == Some(2) && !matches!(c, '\u{1f3fb}'..='\u{1f3ff}') => {
                    self.wide(&text[i..end]);
                }
                // Terminals differ on how wide it makes what it is part of.
                _ => {
                    self.seal_last();
                    self.print(&text[i..end]);
                    self.set_slack(self.slack + 2);
                }
            }
        }
        self.print(&text[from..]);
    }

    /// The character before the cursor is not to be drawn again.
    fn seal_last(&mut self) {
        let (row, col) = self.cursor();
        self.fill(row, row, col.saturating_sub(2), col.max(1));
    }

    /// A character of two columns; in the last one it goes on the next row.
    fn wide(&mut self, c: &str) {
        let (row, col) = self.cursor();
        if col + 1 == self.cols() {
            let held = self.vt.screen().cell(row, col);
            if held.is_some_and(|c| c.has_contents() || c.is_wide_continuation()) {
                // Some terminals blank the column left over.
                self.fill(row, row, col, col + 1);
            }
        }
        self.print(c);
    }

    /// U+FFFD, one column wide in terminals, which vt100 leaves out.
    fn stand_in(&mut self) {
        self.set_style(|s| s.sealed = true);
        self.print("?");
        self.last_char = Some('\u{fffd}');
        self.seal();
    }

    /// Characters that take columns, or go on the one before.
    fn print(&mut self, text: &str) {
        let Some(last) = text.chars().next_back() else {
            return;
        };
        self.last_char = Some(last);
        self.after_char = true;
        let (row, col) = self.cursor();
        let width: usize = text.chars().map(|c| c.width().unwrap_or(0)).sum();
        // Half a wide character may be there; drawn over, terminals may blank the cell before too.
        let (first, any) = self.over_unknown(row, col, width);
        if first && col > 0 && col < self.cols() {
            self.fill(row, row, col - 1, col);
        }
        if any {
            self.set_style(|s| s.sealed = true);
        }
        self.vt.process(text.as_bytes());
        if any {
            self.seal();
        }
        let to = self.cursor().0;
        let over = usize::from(col) + width + usize::from(self.slack) > usize::from(self.cols());
        if self.slack > 0 && over {
            // It may have gone on the next row, or not.
            self.lose_row();
        }
        if over && to >= self.region.1.min(self.size().0.get() - 1) {
            self.touch_all();
        } else {
            self.touch(row, to);
        }
    }

    /// Whether the first, or any, of the cells that `width` columns of text go on isn't known.
    fn over_unknown(&self, row: u16, col: u16, width: usize) -> (bool, bool) {
        let cols = usize::from(self.cols());
        let unknown = |at: usize| {
            let cell = self
                .vt
                .screen()
                .cell((at / cols) as u16, (at % cols) as u16);
            cell.is_some_and(|c| number(c.bgcolor()) == UNKNOWN)
        };
        let from = usize::from(row) * cols + usize::from(col);
        (unknown(from), (from..=from + width).any(unknown))
    }

    /// Terminals keep the cursor on the last column, set to wrap; vt100 has it past that.
    fn unwrap(&mut self) {
        if self.pending() {
            self.vt.process(format!("\x1b[{}G", self.cols()).as_bytes());
        }
    }

    fn line_feed(&mut self, seq: &[u8]) {
        let row = self.cursor().0;
        if self.pending() {
            // Whether the next character still wraps differs.
            self.unwrap();
            self.set_slack(self.cols());
        }
        if row == self.region.1 || row == self.region.0 || self.lost.is_some() {
            self.touch_all();
        }
        self.vt.process(seq);
    }

    fn tab(&mut self, n: u16) {
        if self.pending() || self.tabs {
            self.lose_place();
        }
        if self.slack > 0 {
            // Where the next character would wrap, some terminals make a tab a new row.
            self.lose_row();
            self.set_slack(self.cols());
        }
        for _ in 0..n.min(self.cols()) {
            self.vt.process(b"\t");
        }
    }

    /// What a sequence does; the bytes to send the terminal in its place, if not itself.
    pub fn escape(&mut self, seq: &[u8]) -> Option<Vec<u8>> {
        self.written = true;
        if let Some(params) = sgr_params(seq) {
            if matches!(params.split(';').next(), Some("" | "0")) {
                self.pen_known = true;
            }
            self.set_style(|s| s.apply(params));
            return None;
        }
        self.after_char = false;
        match seq.get(1) {
            Some(b'[') => return self.csi(seq),
            Some(b']' | b'P' | b'_' | b'^' | b'X') => {
                if draws(seq) {
                    self.lose_all();
                }
            }
            _ => self.esc(seq),
        }
        None
    }

    fn esc(&mut self, seq: &[u8]) {
        match &seq[1..] {
            b"7" => self.save(),
            b"8" => self.restore(),
            b"D" => self.line_feed(b"\n"),
            b"E" => {
                self.vt.process(b"\r");
                self.set_slack(0);
                self.line_feed(b"\n");
            }
            // vt100 scrolls the region from the first row, even when that is above it.
            b"M" if self.cursor().0 == 0 && self.region.0 > 0 && self.lost.is_none() => {
                if self.pending() {
                    self.unwrap();
                    self.set_slack(self.cols());
                }
            }
            b"M" => self.line_feed(b"\x1bM"),
            b"c" => {
                let (rows, cols) = self.size();
                let last_char = self.last_char;
                *self = Mirror::new(rows, cols);
                self.last_char = last_char;
                self.touched.fill(true);
                self.written = true;
            }
            b"H" => self.tabs = true,
            [b'(', set] => {
                self.modes.charset = *set != b'B';
                self.seal();
            }
            b"n" | b"o" => {
                self.modes.shifted = true;
                self.seal();
            }
            // Keypad modes, the end of a string, an identity query, and choices of character
            // sets and encodings that only a shift would show.
            b"=" | b">" | b"\\" | b"Z" | b"|" | b"}" | b"~" => {}
            [b')' | b'*' | b'+' | b'-' | b'.' | b'/' | b' ' | b'%', ..] => {}
            _ => self.lose_all(),
        }
    }

    fn save(&mut self) {
        let alt = usize::from(self.vt.screen().alternate_screen());
        self.saved[alt] = Saved {
            pen: self.pen,
            pen_known: self.pen_known,
            link_known: self.link_known,
            slack: self.slack,
            modes: self.modes,
            bad: self.lost.is_some() || !self.modes.places_agree(),
        };
        self.vt.process(b"\x1b7");
    }

    fn restore(&mut self) {
        let alt = usize::from(self.vt.screen().alternate_screen());
        let s = self.saved[alt];
        self.vt.process(b"\x1b8");
        self.pen.style = s.pen.style;
        // Whether the link comes back with the look differs.
        self.link_known &= s.link_known && s.pen.link == self.pen.link;
        self.pen_known = s.pen_known && !s.bad;
        // Whether these come back differs.
        self.modes.unsure |= self.modes.origin != s.modes.origin;
        self.modes.shifted |= s.modes.shifted;
        self.modes.charset = s.modes.charset;
        self.code_pen();
        if s.bad {
            self.lose_place();
        } else {
            self.found();
            self.set_slack(self.slack.max(s.slack));
        }
    }

    fn csi(&mut self, seq: &[u8]) -> Option<Vec<u8>> {
        let body = &seq[2..seq.len() - 1];
        let end = seq[seq.len() - 1];
        let cut = body
            .iter()
            .position(|b| !(0x30..=0x3f).contains(b))
            .unwrap_or(body.len());
        let (params, more) = body.split_at(cut);
        let (private, params) = match params.first() {
            Some(b @ b'<'..=b'?') => (*b, &params[1..]),
            _ => (0, params),
        };
        let numbers: Option<Vec<u16>> = std::str::from_utf8(params).ok().and_then(|p| {
            p.split(';')
                .map(|n| {
                    if n.is_empty() {
                        Some(0)
                    } else {
                        n.parse().ok()
                    }
                })
                .collect()
        });
        let Some(numbers) = numbers else {
            self.lose_all();
            return None;
        };
        match (private, more) {
            (0, b"") => return self.plain_csi(seq, &numbers, end),
            (b'?', b"") => match end {
                b'h' | b'l' => numbers.iter().for_each(|&m| self.mode(m, end == b'h')),
                b'n' | b'c' | b'u' | b'm' | b's' | b'S' | b'i' => {}
                b'W' => self.tabs = true,
                _ => self.lose_all(),
            },
            // Keyboard modes, versions and other queries.
            (b'<' | b'=' | b'>', _) => {}
            // The cursor's shape and bell volumes; mode queries; protection from an erase that
            // is not taken for one here.
            (0, b" ") if matches!(end, b'q' | b't' | b'u') => {}
            (_, b"$") if matches!(end, b'p' | b'w' | b'y') => {}
            (0, b"\"") => {}
            (0, b"!") if end == b'p' => {
                // Not every terminal has this reset.
                let m = &self.modes;
                let odd = m.origin || m.insert || m.no_wrap || m.reverse_wrap || m.charset;
                self.modes.unsure |= odd || self.region != (0, self.size().0.get() - 1);
                self.lose_all();
                self.pen_known = false;
            }
            _ => self.lose_all(),
        }
        None
    }

    fn mode(&mut self, m: u16, on: bool) {
        let old = self.modes;
        match m {
            6 => {
                self.modes.origin = on;
                self.vt.process(if on { b"\x1b[?6h" } else { b"\x1b[?6l" });
                self.found();
                if !on {
                    // Some terminals leave the cursor where it is.
                    self.lose_place();
                }
            }
            7 => self.modes.no_wrap = !on,
            45 => self.modes.reverse_wrap = on,
            69 => self.modes.margins = on,
            3 | 47 | 1047 => self.lose_all(),
            1048 if on => self.save(),
            1048 => self.restore(),
            1049 => self.alternate(on),
            _ => {}
        }
        let ended = (old.no_wrap && !self.modes.no_wrap)
            || (old.reverse_wrap && !self.modes.reverse_wrap)
            || (old.margins && !self.modes.margins);
        if ended {
            self.lose_all();
        }
    }

    fn alternate(&mut self, on: bool) {
        if self.vt.screen().alternate_screen() == on {
            // Terminals differ on whether that clears, saves or restores anything.
            self.lose_all();
            self.pen_known &= on;
            return;
        }
        let (row, col) = self.cursor();
        if on {
            self.save();
            self.vt.process(b"\x1b[?1049h");
            self.saved[1].bad = true;
            let (top, bottom) = self.region;
            let last = self.cols() - 1;
            self.vt.process(
                format!(
                    "\x1b[{};{}r\x1b[{};{}H",
                    top + 1,
                    bottom + 1,
                    row + 1,
                    col.min(last) + 1
                )
                .as_bytes(),
            );
            self.code_pen();
            if col > last {
                self.set_slack(self.cols());
            }
            if let Some(lost) = self.lost.as_mut() {
                *lost = Lost::default();
            }
        } else {
            self.vt.process(b"\x1b[?1049l");
            let (top, bottom) = self.region;
            self.vt
                .process(format!("\x1b[{};{}r", top + 1, bottom + 1).as_bytes());
            self.restore();
            self.forget(0, u16::MAX);
            // Whether the region is one for both screens differs.
            if self.region != (0, self.size().0.get() - 1) {
                self.lose_place();
            }
        }
        self.touched.fill(true);
    }

    fn plain_csi(&mut self, seq: &[u8], numbers: &[u16], end: u8) -> Option<Vec<u8>> {
        let n = numbers[0].max(1);
        let (row, col) = self.cursor();
        let (rows, cols) = (self.size().0.get(), self.cols());
        let (top, bottom) = self.region;
        match end {
            b'A' | b'B' | b'E' | b'F' | b'e' | b'd' => {
                let up = matches!(end, b'A' | b'F');
                let down = matches!(end, b'B' | b'E' | b'e');
                // Whether the region's edge stops it differs.
                let edge = (up && row >= top && row - top < n && top > 0)
                    || (down && row <= bottom && bottom - row < n && bottom + 1 < rows);
                if edge || (end == b'd' && self.modes.origin) {
                    self.lose_place();
                }
                self.unwrap();
                if end == b'e' {
                    self.vt.process(format!("\x1b[{n}B").as_bytes());
                } else {
                    self.vt.process(seq);
                }
                if matches!(end, b'E' | b'F') {
                    self.set_slack(0);
                }
            }
            b'C' | b'D' | b'a' => {
                self.unwrap();
                let way = if end == b'D' { 'D' } else { 'C' };
                self.vt.process(format!("\x1b[{n}{way}").as_bytes());
            }
            b'G' | b'`' => {
                self.vt.process(seq);
                self.set_slack(0);
            }
            b'H' | b'f' => {
                self.vt.process(seq);
                self.found();
            }
            b'I' => self.tab(n),
            b'Z' => {
                if self.pending() {
                    // Whether the next character still wraps differs.
                    self.lose_place();
                }
                self.unwrap();
                if self.tabs || self.slack > 0 {
                    self.set_slack(cols);
                }
                let back =
                    (0..n.min(cols)).fold(col.min(cols - 1), |c, _| c.saturating_sub(1) / 8 * 8);
                self.vt.process(format!("\x1b[{}G", back + 1).as_bytes());
            }
            b'J' | b'K' | b'X' | b'P' | b'@' => self.edit(seq, numbers[0], end),
            b'L' | b'M' => {
                self.unwrap();
                self.vt.process(seq);
                self.touch_all();
                // Some terminals go to the first column.
                self.set_slack(cols);
            }
            b'S' | b'T' if numbers.len() == 1 => {
                self.vt.process(seq);
                self.touch_all();
            }
            b'b' => {
                // The terminal's last character may be one of ours: said in full instead.
                let Some(c) = self.last_char else {
                    self.lose_all();
                    return None;
                };
                let text: String = std::iter::repeat_n(c, n.into()).collect();
                self.chars(&text);
                return Some(text.into_bytes());
            }
            b'r' => {
                let first = n - 1;
                let last = match numbers.get(1) {
                    None | Some(0) => rows - 1,
                    Some(b) => (b - 1).min(rows - 1),
                };
                if first < last {
                    self.vt.process(seq);
                    self.region = (first, last);
                    if !self.modes.origin {
                        self.vt.process(b"\x1b[H");
                    }
                    self.found();
                } else {
                    // Not a region: left as it was, or not.
                    self.lose_all();
                }
            }
            b's' if numbers == [0] => self.save(),
            b'u' if numbers == [0] => self.restore(),
            b'h' | b'l' => {
                for m in numbers {
                    let on = end == b'h';
                    let mode = match m {
                        4 => &mut self.modes.insert,
                        20 => &mut self.modes.newline,
                        2 | 12 => continue,
                        _ => {
                            self.lose_all();
                            continue;
                        }
                    };
                    if std::mem::replace(mode, on) && !on {
                        self.lose_all();
                    }
                }
            }
            b'g' | b'W' => self.tabs = true,
            // Reports, lights, printing, and the window (its size aside).
            b'n' | b'c' | b'q' | b'i' | b'x' | b'y' => {}
            b't' if !matches!(numbers[0], 4 | 8) => {}
            _ => self.lose_all(),
        }
        None
    }

    /// Cells erased (`J`, `K`, `X`), deleted (`P`) or put in (`@`).
    fn edit(&mut self, seq: &[u8], n: u16, end: u8) {
        let (row, _) = self.cursor();
        let last_row = self.size().0.get() - 1;
        let cols = self.cols();
        let pending = self.pending();
        self.unwrap();
        let col = self.cursor().1;
        let erase = matches!(end, b'J' | b'K');
        if erase && n > 2 {
            if end == b'K' || n != 3 {
                self.lose_all(); // `3J` clears lines above the screen.
            }
            return;
        }
        // Where only half of a wide character is touched, terminals differ on the other.
        let wide = (0..cols).any(|c| {
            let cell = self.vt.screen().cell(row, c);
            let half = cell.is_some_and(|c| c.is_wide_continuation());
            half && (!erase || c == col || c == col + 1)
        });
        // What is erased is known, whatever is drawn now.
        self.vt.process(&Pen::default().coded());
        self.vt.process(seq);
        self.code_pen();
        match (end, n) {
            (b'J', 2) => {
                self.touch_all();
                if let Some(lost) = self.lost.as_mut() {
                    *lost = Lost::default();
                }
            }
            (b'J', _) if self.lost.is_some() => self.touch_all(),
            (b'J', 0) => self.touch(row, last_row),
            (b'J', _) => {
                self.touch(0, row);
                if row == 1 {
                    self.forget(0, 0); // Alacritty 0.26 leaves the first row then.
                }
            }
            _ => self.touch(row, row),
        }
        if n < 2 || !erase {
            // Deleting more than is there, some terminals blank as many at the end.
            let more = end == b'P' && n > cols - col;
            if wide || more || (self.slack > 0 && (!erase || n == 1)) {
                self.forget(row, row);
            } else if self.slack > 0 {
                let (a, b) = (col.saturating_sub(self.slack), col + self.slack);
                self.fill(row, row, a, b.min(cols));
            } else if pending && n == 0 || !erase && pending {
                self.fill(row, row, cols - 1, cols);
            }
        }
        if pending {
            // Whether the next character still wraps differs.
            self.set_slack(cols);
        }
    }

    /// The bytes drawn on the terminal to change links, in the model's own terms: they move
    /// nothing else.
    pub fn drawn(&mut self, coded: &[u8]) {
        self.vt.process(coded);
        self.code_pen();
    }

    /// Drop links that are gone from the screen, when there are many.
    pub fn tidy(&mut self) {
        if self.links.full() {
            self.sweep();
        }
    }
}

/// `pen` as the model takes it, for [`Mirror::drawn`].
pub fn coded(pen: Pen) -> Vec<u8> {
    pen.coded()
}

/// Whether a string sequence (OSC, DCS, APC) draws or moves the cursor: pictures, and text in
/// one. The rest are titles, colours, links, queries.
fn draws(seq: &[u8]) -> bool {
    let body = &seq[2..];
    let has = |s: &[u8]| body.windows(s.len()).any(|w| w == s);
    match seq[1] {
        b']' => {
            body.starts_with(b"66;")
                || body.starts_with(b"1337;File")
                || body.starts_with(b"1337;MultipartFile")
        }
        b'P' => {
            let at = body
                .iter()
                .position(|b| !b.is_ascii_digit() && *b != b';')
                .unwrap_or(body.len());
            body.get(at) == Some(&b'q') || body.starts_with(b"tmux;")
        }
        b'_' => body.starts_with(b"G") && (has(b"a=T") || has(b"a=p") || has(b"a=f")),
        _ => false,
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
enum Colour {
    #[default]
    Default,
    /// One of the sixteen named ones, as `3x`/`9x` or `4x`/`10x` choose it.
    Named(u8),
    /// `38;5;n`: some terminals show 0 to 7 of these otherwise than the named ones when bold.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// How a cell looks: every attribute a terminal knows, so a cell drawn again looks the same.
#[derive(Clone, Default, PartialEq, Eq, Hash, Debug)]
pub struct Style {
    /// SGR 1 to 9 (4 aside) as bits, and 53 (overline) as bit 0.
    on: u16,
    /// 0 none, 1 plain, 2 double, 3 curly, 4 dotted, 5 dashed.
    underline: u8,
    fg: Colour,
    bg: Colour,
    under: Colour,
    /// Not a look: the cell is not to be drawn again (it may be in another column, or show
    /// another character than its text).
    sealed: bool,
    /// Not known what is there.
    unknown: bool,
}

/// The parameters of a colour and look sequence (`CSI … m`).
pub fn sgr_params(seq: &[u8]) -> Option<&str> {
    let p = seq.strip_prefix(b"\x1b[")?.strip_suffix(b"m")?;
    let plain = p
        .iter()
        .all(|b| b.is_ascii_digit() || matches!(b, b';' | b':'));
    std::str::from_utf8(p).ok().filter(|_| plain)
}

impl Style {
    fn apply(&mut self, params: &str) {
        let mut it = params.split(';');
        while let Some(p) = it.next() {
            let (code, sub) = p.split_once(':').unwrap_or((p, ""));
            let code: u16 = if code.is_empty() {
                0
            } else {
                code.parse().unwrap_or(u16::MAX)
            };
            match code {
                0 => {
                    *self = Style {
                        sealed: self.sealed,
                        ..Style::default()
                    }
                }
                4 if !sub.is_empty() => self.underline = sub.parse().unwrap_or(1),
                4 => self.underline = 1,
                1..=9 => self.on |= 1 << code,
                21 => self.underline = 2,
                22 => self.on &= !(1 << 1 | 1 << 2),
                24 => self.underline = 0,
                25 => self.on &= !(1 << 5 | 1 << 6),
                23 | 27..=29 => self.on &= !(1 << (code - 20)),
                53 => self.on |= 1,
                55 => self.on &= !1,
                30..=37 => self.fg = Colour::Named((code - 30) as u8),
                90..=97 => self.fg = Colour::Named((code - 82) as u8),
                40..=47 => self.bg = Colour::Named((code - 40) as u8),
                100..=107 => self.bg = Colour::Named((code - 92) as u8),
                39 => self.fg = Colour::Default,
                49 => self.bg = Colour::Default,
                59 => self.under = Colour::Default,
                38 | 48 | 58 => {
                    let colour = if sub.is_empty() {
                        colour(&mut it)
                    } else {
                        // `2::r:g:b` names a colour space (usually empty) before the colour.
                        let parts: Vec<&str> = sub.split(':').collect();
                        if parts.len() > 4 {
                            colour(&mut [&parts[..1], &parts[2..]].concat().into_iter())
                        } else {
                            colour(&mut parts.into_iter())
                        }
                    };
                    if let Some(c) = colour {
                        match code {
                            38 => self.fg = c,
                            48 => self.bg = c,
                            _ => self.under = c,
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The sequence that sets exactly this look.
    pub fn sequence(&self) -> Vec<u8> {
        let mut s = String::from("\x1b[0");
        for n in (1..=9).filter(|n| self.on & (1 << n) != 0) {
            s.push_str(&format!(";{n}"));
        }
        if self.on & 1 != 0 {
            s.push_str(";53");
        }
        match self.underline {
            0 => {}
            1 => s.push_str(";4"),
            n => s.push_str(&format!(";4:{n}")),
        }
        for (base, c) in [(30, self.fg), (40, self.bg), (50, self.under)] {
            match c {
                Colour::Default => {}
                Colour::Named(n @ 0..=7) => s.push_str(&format!(";{}", base + i32::from(n))),
                Colour::Named(n) => s.push_str(&format!(";{}", base + 52 + i32::from(n))),
                Colour::Indexed(n) => s.push_str(&format!(";{};5;{n}", base + 8)),
                Colour::Rgb(r, g, b) => s.push_str(&format!(";{};2;{r};{g};{b}", base + 8)),
            }
        }
        s.push('m');
        s.into_bytes()
    }
}

fn colour<'a>(it: &mut impl Iterator<Item = &'a str>) -> Option<Colour> {
    let mut n = || {
        it.next().and_then(|p| {
            if p.is_empty() {
                Some(0)
            } else {
                p.parse().ok()
            }
        })
    };
    match n()? {
        5u8 => n().map(Colour::Indexed),
        2 => Some(Colour::Rgb(n()?, n()?, n()?)),
        _ => None,
    }
}
