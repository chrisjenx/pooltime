//! The links in a session's output on its way to the terminal ([`Relink`]).
//!
//! Claude Code draws a screen, not a text: it places words with cursor moves, breaks a long path
//! over rows, and on a redraw sends only the cells that changed, so what looks like a file name
//! in the bytes may be the middle of one. So the output goes on as it is, a model of the screen
//! follows it, and at the end of each frame the file references are looked for on that screen
//! ([`super::wrapped`]). Cells whose link should change are then drawn again as they are, with
//! the new link, inside the same frame: before its end marker, or in one of our own.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::num::NonZeroU16;

use unicode_width::UnicodeWidthChar;

use super::escapes::pieces;
use super::links::{link_path, osc8_uri, terminator_len, Target};
use super::relay::{SYNC_BEGIN, SYNC_END};
use super::wrapped::{self, Row, FENCE, MARGIN};

const CLOSE: &[u8] = b"\x1b]8;;\x1b\\";

/// A session's output on its way to the terminal, its file references pointed at a [`Target`]:
/// `file://` hyperlinks and hyperlinks to relative or absolute paths are pointed at it, and file
/// paths on screen become hyperlinks to it, the rows of a broken one a single link (OSC 8's
/// `id`). Everything else, and the text of the session's own links, stays as it is.
pub struct Relink {
    target: Target,
    /// The terminal's screen. Colours stand for what a cell really carries: the foreground is
    /// its link (an index into `links`), the background its look (into `styles`).
    model: vt100::Parser,
    pen: Pen,
    /// The pen kept by a cursor save, on the main and the alternate screen.
    saved: [Pen; 2],
    styles: Table<Style>,
    links: Table<Link>,
    /// The session's own synchronized frame is open.
    in_frame: bool,
    /// Something was drawn since the links were last looked at.
    dirty: bool,
    /// The session wrote something.
    written: bool,
    /// The terminal was resized and not cleared since: what it shows is not known.
    stale: bool,
    modes: Modes,
}

/// Modes under which drawing a cell again would not give the same cell.
#[derive(Default)]
struct Modes {
    origin: bool,
    insert: bool,
    margins: bool,
    /// Line drawing characters chosen, or shifted to.
    charset: bool,
    shifted: bool,
}

impl Modes {
    fn plain(&self) -> bool {
        !(self.origin || self.insert || self.margins || self.charset || self.shifted)
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Pen {
    style: u32,
    link: u32,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Link {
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

/// Values by number, each kept once; 0 is the first.
struct Table<T> {
    all: Vec<T>,
    at: HashMap<T, u32>,
}

impl<T: Clone + Eq + Hash> Table<T> {
    fn new(zero: T) -> Table<T> {
        Table {
            all: vec![zero.clone()],
            at: HashMap::from([(zero, 0)]),
        }
    }

    fn id(&mut self, v: T) -> u32 {
        if let Some(&i) = self.at.get(&v) {
            return i;
        }
        let i = self.all.len() as u32;
        self.all.push(v.clone());
        self.at.insert(v, i);
        i
    }

    fn get(&self, i: u32) -> &T {
        self.all.get(i as usize).unwrap_or(&self.all[0])
    }
}

fn number(c: vt100::Color) -> u32 {
    match c {
        vt100::Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        _ => 0,
    }
}

impl Pen {
    /// The colours that stand for it in the model.
    fn coded(self) -> Vec<u8> {
        let [_, r, g, b] = self.link.to_be_bytes();
        let [_, x, y, z] = self.style.to_be_bytes();
        format!("\x1b[0;38;2;{r};{g};{b};48;2;{x};{y};{z}m").into_bytes()
    }
}

/// Cells of a row to draw again, all with the same look and link.
struct Run {
    row: u16,
    col: u16,
    text: String,
    pen: Pen,
}

impl Relink {
    pub fn new(target: Target, rows: NonZeroU16, cols: NonZeroU16) -> Relink {
        Relink {
            target,
            model: vt100::Parser::new(rows, cols, 0),
            pen: Pen::default(),
            saved: Default::default(),
            styles: Table::new(Style::default()),
            links: Table::new(Link::None),
            in_frame: false,
            dirty: false,
            written: false,
            stale: false,
            modes: Modes::default(),
        }
    }

    /// The terminal has another size now. Its rows may have moved in a way of its own, so nothing
    /// is linked until the session clears the screen (Claude Code does so on every resize).
    pub fn resize(&mut self, rows: NonZeroU16, cols: NonZeroU16) {
        if self.model.screen().size() != (rows, cols) {
            self.model.set_size(rows, cols);
            self.stale = self.written;
        }
    }

    /// The screen was cleared and its modes reset, for another attach.
    pub fn restart(&mut self) {
        let (rows, cols) = self.model.screen().size();
        *self = Relink::new(self.target.clone(), rows, cols);
    }

    /// `out` (whole escape sequences and characters) as it goes to the terminal.
    pub fn apply(&mut self, out: &[u8]) -> Vec<u8> {
        self.written |= !out.is_empty();
        let mut res = Vec::with_capacity(out.len() + 64);
        for piece in pieces(out) {
            if piece[0] != 0x1b {
                self.text(piece);
                res.extend_from_slice(piece);
            } else if piece == SYNC_END {
                if std::mem::take(&mut self.in_frame) {
                    res.extend(self.paint());
                }
                res.extend_from_slice(piece);
            } else if let Some(uri) = osc8_uri(piece) {
                let seq = self.pointed(piece, uri);
                self.pen.link = if uri.is_empty() {
                    0
                } else {
                    self.links.id(Link::Theirs(seq.clone()))
                };
                self.code_pen();
                res.extend(seq);
            } else {
                self.escape(piece);
                res.extend_from_slice(piece);
            }
        }
        if !self.in_frame {
            let paint = self.paint();
            if !paint.is_empty() {
                res.extend([SYNC_BEGIN, &paint, SYNC_END].concat());
            }
        }
        res
    }

    /// The session's hyperlink `seq` to `uri`, pointed at the target when it is to a file.
    fn pointed(&self, seq: &[u8], uri: &[u8]) -> Vec<u8> {
        let url =
            link_path(uri, &self.target.cwd).and_then(|(path, line)| self.target.url(&path, line));
        let Some(url) = url else {
            return seq.to_vec();
        };
        let t = terminator_len(seq);
        [
            &seq[..seq.len() - uri.len() - t],
            url.as_bytes(),
            &seq[seq.len() - t..],
        ]
        .concat()
    }

    fn code_pen(&mut self) {
        self.model.process(&self.pen.coded());
    }

    fn set_style(&mut self, change: impl FnOnce(&mut Style)) {
        let mut style = self.styles.get(self.pen.style).clone();
        change(&mut style);
        let id = self.styles.id(style);
        if id != self.pen.style {
            self.pen.style = id;
            self.code_pen();
        }
    }

    /// Text and control characters. After a character terminals don't agree on the width of, the
    /// columns of what follows are not known until the cursor is placed again.
    fn text(&mut self, text: &[u8]) {
        self.dirty = true;
        let Ok(chars) = std::str::from_utf8(text) else {
            self.model.process(text);
            self.set_style(|s| s.adrift = true);
            return;
        };
        let mut from = 0;
        for (i, c) in chars.char_indices() {
            match c {
                '\x0e' => self.modes.shifted = true,
                '\x0f' => self.modes.shifted = false,
                _ => {}
            }
            let adrift = self.styles.get(self.pen.style).adrift;
            let odd = (!c.is_control() && c.width() == Some(0))
                || matches!(c, '\u{1f1e6}'..='\u{1f1ff}' | '\u{1f3fb}'..='\u{1f3ff}');
            if (odd && !adrift) || (c == '\r' && adrift) {
                let end = i + c.len_utf8();
                self.model.process(&text[from..end]);
                from = end;
                self.set_style(|s| s.adrift = odd);
            }
        }
        self.model.process(&text[from..]);
    }

    fn escape(&mut self, seq: &[u8]) {
        if let Some(params) = sgr_params(seq) {
            self.set_style(|s| s.apply(params));
            return;
        }
        let alt = usize::from(self.model.screen().alternate_screen());
        match seq {
            SYNC_BEGIN => self.in_frame = true,
            b"\x1b7" | b"\x1b[s" => {
                self.saved[alt] = self.pen;
                self.model.process(b"\x1b7");
                return;
            }
            b"\x1b8" | b"\x1b[u" => {
                self.model.process(b"\x1b8");
                self.restore_pen(alt);
                return;
            }
            b"\x1bc" => {
                let target = std::mem::take(&mut self.target);
                let (rows, cols) = self.model.screen().size();
                *self = Relink::new(target, rows, cols);
            }
            b"\x1b[!p" => {
                self.modes = Modes::default();
                self.pen.style = 0;
                self.code_pen();
            }
            b"\x1b[2J" => self.stale = false,
            b"\x1b[4h" => self.modes.insert = true,
            b"\x1b[4l" => self.modes.insert = false,
            [0x1b, b'(', set] => self.modes.charset = *set != b'B',
            _ => {}
        }
        let mode = seq
            .strip_prefix(b"\x1b[?")
            .and_then(|m| m.split_last())
            .filter(|(end, _)| matches!(end, b'h' | b'l'));
        if let Some((end, numbers)) = mode {
            let on = *end == b'h';
            for m in numbers.split(|&b| b == b';') {
                match m {
                    b"6" => self.modes.origin = on,
                    b"69" => self.modes.margins = on,
                    b"1049" if on => {
                        self.saved[0] = self.pen;
                        self.stale = false;
                    }
                    b"1049" => {
                        self.model.process(seq);
                        self.restore_pen(0);
                        return;
                    }
                    _ => {}
                }
            }
        }
        self.dirty = true;
        self.model.process(seq);
        // The cursor was placed: its column is known again.
        let placed =
            seq.starts_with(b"\x1b[") && matches!(seq.last(), Some(b'G' | b'H' | b'f' | b'`'));
        if placed && self.styles.get(self.pen.style).adrift {
            self.set_style(|s| s.adrift = false);
        }
    }

    fn restore_pen(&mut self, screen: usize) {
        self.pen.style = self.saved[screen].style;
        self.code_pen();
    }

    fn pen_at(&self, row: u16, col: u16) -> Pen {
        let cell = self.model.screen().cell(row, col);
        cell.map_or_else(Pen::default, |c| Pen {
            style: number(c.bgcolor()),
            link: number(c.fgcolor()),
        })
    }

    /// Draw again the cells whose link is not what it should be; nothing when all are right.
    fn paint(&mut self) -> Vec<u8> {
        if !self.dirty || self.stale || !self.modes.plain() {
            return Vec::new();
        }
        self.dirty = false;
        let runs = self.runs();
        if runs.is_empty() {
            return Vec::new();
        }
        let (rows, cols) = self.model.screen().size();
        let (row, col) = self.model.screen().cursor_position();
        // The same again in the model, in its colours.
        let mut coded = Vec::new();
        let mut out = Vec::new();
        if self.pen.link != 0 {
            out.extend_from_slice(CLOSE);
        }
        for r in &runs {
            self.draw(r, &mut out, &mut coded);
        }
        self.model.process(&coded);
        coded.clear();
        // The cursor goes back. Past the last column, where the next character starts a new row,
        // it only gets by drawing that column's.
        let row = row.min(rows.get() - 1);
        if col >= cols.get() {
            let mut at = cols.get() - 1;
            let screen = self.model.screen();
            if at > 0
                && screen
                    .cell(row, at)
                    .is_some_and(|c| c.is_wide_continuation())
            {
                at -= 1;
            }
            let text = screen.cell(row, at).map_or("", |c| c.contents());
            let last = Run {
                row,
                col: at,
                text: if text.is_empty() { " " } else { text }.to_owned(),
                pen: self.pen_at(row, at),
            };
            self.draw(&last, &mut out, &mut coded);
        } else {
            let place = format!("\x1b[{};{}H", row + 1, col + 1);
            out.extend_from_slice(place.as_bytes());
            coded.extend_from_slice(place.as_bytes());
        }
        out.extend(self.styles.get(self.pen.style).sequence());
        if let Link::Theirs(open) = self.links.get(self.pen.link) {
            out.extend_from_slice(open);
        }
        coded.extend(self.pen.coded());
        self.model.process(&coded);
        out
    }

    fn draw(&self, r: &Run, out: &mut Vec<u8>, coded: &mut Vec<u8>) {
        let place = format!("\x1b[{};{}H", r.row + 1, r.col + 1);
        out.extend_from_slice(place.as_bytes());
        out.extend(self.styles.get(r.pen.style).sequence());
        match self.links.get(r.pen.link) {
            Link::None => out.extend_from_slice(r.text.as_bytes()),
            Link::Theirs(open) => {
                out.extend([open, r.text.as_bytes(), CLOSE].concat());
            }
            Link::Ours { url, n, .. } => {
                out.extend(format!("\x1b]8;id=pt{n};{url}\x1b\\{}", r.text).into_bytes());
                out.extend_from_slice(CLOSE);
            }
        }
        coded.extend_from_slice(place.as_bytes());
        coded.extend(r.pen.coded());
        coded.extend_from_slice(r.text.as_bytes());
    }

    /// The cells whose link should change, with the one they should have.
    fn runs(&mut self) -> Vec<Run> {
        let (rows, cols) = self.model.screen().size();
        let cols = cols.get();
        let found = {
            let screen = self.model.screen();
            let grid: Vec<Row> = (0..rows.get()).map(|r| self.row(screen, r, cols)).collect();
            let kept = |at: &[(usize, u16, u16)]| match self.links.get(self.link_of(at)?) {
                Link::Ours { url, text, .. } => Some((text.clone(), url.clone())),
                _ => None,
            };
            wrapped::refs(&grid, cols, MARGIN, true, &self.target, &kept)
        };
        // A reference already linked right keeps its link, whichever number that has.
        let mut used = HashSet::new();
        let ids: Vec<Option<u32>> = found
            .iter()
            .map(|r| {
                let id = self.link_of(&r.at)?;
                let same = matches!(self.links.get(id),
                    Link::Ours { url, text, .. } if *url == r.url && *text == r.text);
                (same && used.insert(id)).then_some(id)
            })
            .collect();
        let mut want: HashMap<(u16, u16), u32> = HashMap::new();
        for (r, id) in found.into_iter().zip(ids) {
            let id = id.unwrap_or_else(|| {
                (0..)
                    .map(|n| {
                        self.links.id(Link::Ours {
                            url: r.url.clone(),
                            text: r.text.clone(),
                            n,
                        })
                    })
                    .find(|&id| used.insert(id))
                    .unwrap_or_default()
            });
            for (row, from, to) in r.at {
                want.extend((from..to).map(|c| ((row as u16, c), id)));
            }
        }
        let screen = self.model.screen();
        let mut runs: Vec<Run> = Vec::new();
        for row in 0..rows.get() {
            let mut next = None;
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col).filter(|c| c.has_contents()) else {
                    continue;
                };
                let now = self.pen_at(row, col);
                let link = want.get(&(row, col)).copied().unwrap_or(0);
                if now.link == link || matches!(self.links.get(now.link), Link::Theirs(_)) {
                    continue;
                }
                let pen = Pen { link, ..now };
                match runs.last_mut() {
                    Some(r) if next == Some(col) && r.pen == pen => {
                        r.text.push_str(cell.contents())
                    }
                    _ => runs.push(Run {
                        row,
                        col,
                        text: cell.contents().to_owned(),
                        pen,
                    }),
                }
                next = Some(col + if cell.is_wide() { 2 } else { 1 });
            }
        }
        runs
    }

    /// The link all the cells `at` (row, from, to) carry.
    fn link_of(&self, at: &[(usize, u16, u16)]) -> Option<u32> {
        let mut links = at.iter().flat_map(|&(row, from, to)| {
            (from..to).filter_map(move |c| {
                let cell = self.model.screen().cell(row as u16, c)?;
                (!cell.is_wide_continuation()).then(|| number(cell.fgcolor()))
            })
        });
        let first = links.next()?;
        links.all(|l| l == first).then_some(first)
    }

    fn row(&self, screen: &vt100::Screen, row: u16, cols: u16) -> Row {
        let mut out = Row::default();
        out.wrapped = screen.row_wrapped(row);
        for col in 0..cols {
            let Some(cell) = screen.cell(row, col).filter(|c| !c.is_wide_continuation()) else {
                continue;
            };
            let theirs = cell.has_contents()
                && (matches!(self.links.get(number(cell.fgcolor())), Link::Theirs(_))
                    || self.styles.get(number(cell.bgcolor())).adrift);
            let text = if theirs { FENCE } else { cell.contents() };
            out.push(text, if cell.is_wide() { 2 } else { 1 });
        }
        out
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
enum Colour {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// How a cell looks: every attribute a terminal knows, so a cell drawn again looks the same.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct Style {
    /// SGR 1 to 9 (4 aside) as bits, and 53 (overline) as bit 0.
    on: u16,
    /// 0 none, 1 plain, 2 double, 3 curly, 4 dotted, 5 dashed.
    underline: u8,
    fg: Colour,
    bg: Colour,
    under: Colour,
    /// Not a look: the terminal may show the cell in another column ([`Relink::text`]).
    adrift: bool,
}

/// The parameters of a colour and look sequence (`CSI … m`).
fn sgr_params(seq: &[u8]) -> Option<&str> {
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
                        adrift: self.adrift,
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
                30..=37 => self.fg = Colour::Indexed((code - 30) as u8),
                90..=97 => self.fg = Colour::Indexed((code - 82) as u8),
                40..=47 => self.bg = Colour::Indexed((code - 40) as u8),
                100..=107 => self.bg = Colour::Indexed((code - 92) as u8),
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
    fn sequence(&self) -> Vec<u8> {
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
                Colour::Indexed(n @ 0..=7) if base < 50 => {
                    s.push_str(&format!(";{}", base + i32::from(n)))
                }
                Colour::Indexed(n @ 8..=15) if base < 50 => {
                    s.push_str(&format!(";{}", base + 52 + i32::from(n)));
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "http://127.0.0.1:9/t/mini/s-1";
    /// The folder of the paths Claude Code was recorded drawing, 93 characters long.
    const MOCKS: &str = "/Users/me/git/app/.claude/worktrees/agent-x/docs/superpowers/mocks/\
                         2026-12-21-navigator-card/";
    /// How Claude Code starts and ends a frame (its cursor parked on the bottom rows).
    const BEGIN: &str = "\x1b[?2026h\x1b[H";
    const END: &str = "\x1b[30;1H\x1b[28;3H\x1b[?2026l";

    fn n(v: u16) -> NonZeroU16 {
        NonZeroU16::new(v).unwrap()
    }

    fn target() -> Target {
        Target {
            base: Some(BASE.into()),
            cwd: "/Users/me/app".into(),
        }
    }

    fn at(path: &str) -> String {
        format!("{BASE}{path}")
    }

    /// A terminal, kept apart from the code under test: what it shows, and each cell's link.
    struct Term {
        look: vt100::Parser,
        links: vt100::Parser,
        /// (parameters, URL) of the links, by number less one.
        all: Vec<(String, String)>,
        /// Cells painted outside a synchronized frame would flicker.
        in_frame: bool,
    }

    /// A link's text on each of its rows, and its URL.
    type Linked = (Vec<String>, String);

    /// A link on screen: its URL, `id`, and text on each row it is on.
    #[derive(Clone, Debug, PartialEq)]
    struct On {
        url: String,
        id: String,
        rows: Vec<(u16, u16, String)>,
    }

    impl Term {
        fn new(rows: u16, cols: u16) -> Term {
            Term {
                look: vt100::Parser::new(n(rows), n(cols), 0),
                links: vt100::Parser::new(n(rows), n(cols), 0),
                all: Vec::new(),
                in_frame: false,
            }
        }

        fn feed(&mut self, bytes: &[u8]) {
            self.look.process(bytes);
            for p in pieces(bytes) {
                if p == SYNC_BEGIN {
                    assert!(!self.in_frame, "a frame inside a frame ends it early");
                    self.in_frame = true;
                } else if p == SYNC_END {
                    self.in_frame = false;
                }
                if let Some(uri) = osc8_uri(p) {
                    let i = if uri.is_empty() {
                        0
                    } else {
                        let p = String::from_utf8(p.to_vec()).unwrap();
                        let id = p[4..].split(';').next().unwrap().to_owned();
                        self.all
                            .push((id, String::from_utf8(uri.to_vec()).unwrap()));
                        self.all.len()
                    };
                    let code = format!("\x1b[38;2;0;{};{}m", i / 256, i % 256);
                    self.links.process(code.as_bytes());
                } else if sgr_params(p).is_none() {
                    self.links.process(p);
                }
            }
        }

        fn links(&self) -> Vec<On> {
            let (rows, cols) = self.links.screen().size();
            let mut out: Vec<On> = Vec::new();
            for r in 0..rows.get() {
                let mut last: Option<(u32, u16)> = None;
                for c in 0..cols.get() {
                    let Some(cell) = self.links.screen().cell(r, c) else {
                        continue;
                    };
                    let i = number(cell.fgcolor());
                    if !cell.has_contents() || i == 0 {
                        continue;
                    }
                    let (id, url) = self.all[i as usize - 1].clone();
                    let joined = last.is_some_and(|(_, next)| next == c);
                    let same = |o: &On| o.url == url && o.id == id;
                    let next = c + if cell.is_wide() { 2 } else { 1 };
                    last = Some((i, next));
                    match out.iter_mut().rev().find(|o| same(o)) {
                        Some(o) if joined && o.rows.last().unwrap().0 == r => {
                            o.rows.last_mut().unwrap().2.push_str(cell.contents());
                        }
                        Some(o) if !id.is_empty() => o.rows.push((r, c, cell.contents().into())),
                        _ => out.push(On {
                            url,
                            id,
                            rows: vec![(r, c, cell.contents().into())],
                        }),
                    }
                }
            }
            out
        }

        /// Each link's text on its rows, and its URL.
        fn texts(&self) -> Vec<Linked> {
            self.links()
                .into_iter()
                .map(|l| (l.rows.into_iter().map(|r| r.2).collect(), l.url))
                .collect()
        }
    }

    /// The session's output `reads` through a [`Relink`] on a terminal, whose picture and cursor
    /// are checked against the same output without it after each read.
    fn run(rows: u16, cols: u16, reads: &[&[u8]]) -> Term {
        let mut r = Relink::new(target(), n(rows), n(cols));
        let mut t = Term::new(rows, cols);
        let mut plain = vt100::Parser::new(n(rows), n(cols), 0);
        for read in reads {
            t.feed(&r.apply(read));
            plain.process(read);
            same_picture(t.look.screen(), plain.screen());
        }
        t
    }

    fn same_picture(got: &vt100::Screen, want: &vt100::Screen) {
        assert_eq!(got.cursor_position(), want.cursor_position());
        assert_eq!(got.hide_cursor(), want.hide_cursor());
        assert_eq!(got.attributes_formatted(), want.attributes_formatted());
        assert_eq!(got.contents_formatted(), want.contents_formatted());
    }

    fn link(rows: &[&str], url: &str) -> Linked {
        (rows.iter().map(|r| (*r).to_owned()).collect(), url.into())
    }

    /// Rows drawn as Claude Code does: (row, column, text), 0-based, in one frame.
    fn frame(at: &[(u16, u16, &str)]) -> String {
        let mut s = String::from(BEGIN);
        for (r, c, text) in at {
            s.push_str(&format!("\x1b[H\r\x1b[{c}C\x1b[{r}B{text}"));
        }
        s.replace("\x1b[0C", "").replace("\x1b[0B", "") + END
    }

    /// The four paths of the report, broken where they were, as recorded from Claude Code (2.1,
    /// 120 columns wide): the last word of the first row is cut mid-word, before `.png`, after a
    /// dot and after a dash.
    #[test]
    fn a_path_broken_over_rows_is_one_link() {
        for (first, rest) in [
            ("paywall-coming-so", "on-light.png"),
            ("paywall-coming-so", "on-dark.png"),
            ("site-landing-412.", "png"),
            ("site-coming-soon-", "1200.png"),
            ("paywall-coming-soon-light", ".png"),
        ] {
            let a = format!("{MOCKS}{first}");
            let cols = 2 + a.len() as u16;
            let s = format!("{BEGIN}\r\x1b[2C\x1b[14B{a}\r\x1b[2C\x1b[1B{rest}{END}");
            let t = run(30, cols, &[s.as_bytes()]);
            let links = t.links();
            assert_eq!(links.len(), 1, "{links:?}");
            assert_eq!(links[0].url, at(&format!("{a}{rest}")));
            assert_eq!(links[0].rows, [(14, 2, a.clone()), (15, 2, rest.into())]);
            assert!(links[0].id.starts_with("id="), "one link to the terminal");
            // The same from any two reads, and never a wrong link between them.
            for cut in 0..s.len() {
                let whole = super::super::escapes::whole_len(&s.as_bytes()[..cut]);
                let (x, y) = s.as_bytes().split_at(whole);
                assert_eq!(run(30, cols, &[x]).links(), [], "{cut}");
                assert_eq!(run(30, cols, &[x, y]).links(), links, "{cut}");
            }
        }
    }

    /// The report's lines all at once, each path a link of its own.
    #[test]
    fn broken_paths_in_a_list_are_links_of_their_own() {
        let names = [
            ("paywall-coming-so", "on-light.png"),
            ("paywall-coming-so", "on-dark.png"),
            ("site-landing-412.", "png"),
            ("site-coming-soon-", "1200.png"),
        ];
        let rows: Vec<(u16, u16, String)> = (0u16..)
            .zip(names)
            .flat_map(|(i, (a, b))| {
                [
                    (3 + 2 * i, 2, format!("{MOCKS}{a}")),
                    (4 + 2 * i, 2, b.into()),
                ]
            })
            .collect();
        let at_rows: Vec<(u16, u16, &str)> =
            rows.iter().map(|(r, c, t)| (*r, *c, &t[..])).collect();
        let cols = 2 + MOCKS.len() as u16 + 17;
        let t = run(30, cols, &[frame(&at_rows).as_bytes()]);
        let got: Vec<String> = t.links().into_iter().map(|l| l.url).collect();
        let want: Vec<String> = names.map(|(a, b)| at(&format!("{MOCKS}{a}{b}"))).to_vec();
        assert_eq!(got, want);
        // Rows drawn in any order, in frames of their own, end up the same.
        let mut back = at_rows.clone();
        back.reverse();
        let frames: Vec<String> = back.iter().map(|r| frame(&[*r])).collect();
        let reads: Vec<&[u8]> = frames.iter().map(|f| f.as_bytes()).collect();
        assert_eq!(run(30, cols, &reads).texts(), t.texts());
    }

    fn raw(s: &str) -> String {
        String::from_utf8(Relink::new(target(), n(24), n(200)).apply(s.as_bytes())).unwrap()
    }

    fn osc8(uri: &str, text: &str) -> String {
        format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\")
    }

    #[test]
    fn file_hyperlinks_point_at_the_view() {
        assert_eq!(
            raw(&osc8("file:///Users/me/app/shot%201.png", "shot")),
            osc8(&at("/Users/me/app/shot%201.png"), "shot")
        );
        assert_eq!(
            raw("\x1b]8;id=1;file://mini.lan/tmp/a.html\x07x\x1b]8;;\x07"),
            format!("\x1b]8;id=1;{}\x07x\x1b]8;;\x07", at("/tmp/a.html"))
        );
        let web = osc8("https://example.com/Users/x.png", "/Users/me/a.png");
        assert_eq!(raw(&web), web, "other links and their text are kept");
        for other in [
            "mailto:me@example.com",
            "#top",
            "//cdn.example.com/x.js",
            "",
        ] {
            let l = osc8(other, "x");
            assert_eq!(raw(&l), l, "{other:?}");
        }
    }

    /// Claude Code links a markdown link's target as written: `[summary](docs/summary.md)`.
    #[test]
    fn hyperlinks_to_relative_paths_are_joined_to_the_sessions_folder() {
        assert_eq!(
            raw("\x1b]8;id=7;docs/summary.md\x07summary\x1b]8;;\x07"),
            format!(
                "\x1b]8;id=7;{}\x07summary\x1b]8;;\x07",
                at("/Users/me/app/docs/summary.md")
            )
        );
        assert_eq!(
            raw(&osc8("../other/a%20b.md#L3", "a")),
            osc8(&at("/Users/me/other/a%20b.md?line=3#L3"), "a")
        );
        assert_eq!(
            raw(&osc8("~/notes/x.md", "x")),
            osc8(&at("/~/notes/x.md"), "x")
        );
        let none = Target {
            base: Some(BASE.into()),
            cwd: String::new(),
        };
        let l = osc8("docs/summary.md", "s");
        assert_eq!(
            String::from_utf8(Relink::new(none, n(24), n(200)).apply(l.as_bytes())).unwrap(),
            l,
            "without a folder a relative link is left alone"
        );
    }

    /// What the text `s` is linked to: (text, path).
    fn found(s: &str) -> Vec<(String, String)> {
        // Not on the first row, where a name could be the rest of one scrolled away.
        run(24, 200, &[b"\n", s.as_bytes()])
            .texts()
            .into_iter()
            .map(|(t, u)| (t.concat(), u.strip_prefix(BASE).unwrap().to_owned()))
            .collect()
    }

    fn pair(text: &str, path: &str) -> (String, String) {
        (text.into(), path.into())
    }

    #[test]
    fn file_paths_in_text_become_links() {
        let mock = "/Users/me/app/build/mock.png";
        assert_eq!(found(&format!("saved to {mock}.")), [pair(mock, mock)]);
        assert_eq!(
            found("see /tmp/a b.xyz"),
            [],
            "no extension before the space"
        );
        assert_eq!(found("dir /Users/me/app/ and a/Users/x.xyz"), []);
        assert_eq!(
            found("at /etc/hosts.txt and ~/x/n.md"),
            [pair("~/x/n.md", "/~/x/n.md")],
            "only usual absolute starts; `~/` is the machine's home"
        );
    }

    #[test]
    fn relative_file_names_join_the_sessions_folder_with_their_line() {
        // As Claude Code draws them: words placed with cursor moves, a name after `(`.
        assert_eq!(
            found("\x1b[1mWrite\x1b[22m(profile-compare.html)"),
            [pair(
                "profile-compare.html",
                "/Users/me/app/profile-compare.html"
            )]
        );
        assert_eq!(
            found("to\x1b[24G\x1b[1mdocs/summary.md\x1b[89G"),
            [pair("docs/summary.md", "/Users/me/app/docs/summary.md")]
        );
        assert_eq!(
            found("see docs/notes.md:2, then ./a/../src/app.rs:10:4."),
            [
                pair("docs/notes.md:2", "/Users/me/app/docs/notes.md?line=2#L2"),
                pair(
                    "./a/../src/app.rs:10:4",
                    "/Users/me/app/src/app.rs?line=10#L10"
                ),
            ]
        );
        for prose in [
            "e.g. this",
            "see example.com today",
            "version v1.16.1",
            "user@example.com",
            "https://example.com/a.html",
            "a.b.q",
            ".env",
        ] {
            assert_eq!(found(prose), [], "{prose:?}");
        }
        assert_eq!(found("word.md.").len(), 1);
        assert_eq!(found("scp host:notes.txt").len(), 1);
        assert_eq!(
            found("mid-word x/y.md"),
            [pair("x/y.md", "/Users/me/app/x/y.md")]
        );
    }

    #[test]
    fn escape_sequences_are_never_touched() {
        let s = "\r\n\x1b[38;5;2m/Users/me/x.png\x1b[0m \x1b]0;/Users/me/t.txt notes.md\x07";
        assert!(
            raw(s).starts_with(s),
            "the output goes on as it is: {:?}",
            raw(s)
        );
        assert_eq!(found(s), [pair("/Users/me/x.png", "/Users/me/x.png")]);
        // A charset choice (nF) is three bytes.
        assert_eq!(
            found("\x1b(B/tmp/x.png"),
            [pair("/tmp/x.png", "/tmp/x.png")]
        );
        // BEL ends an OSC only: a DCS runs on to its ST, path and all.
        let dcs = "\x1bPq\x07 /tmp/x.png\x1b\\";
        assert_eq!(raw(dcs), dcs);
    }

    #[test]
    fn the_sessions_own_links_are_left_alone() {
        let t = run(
            4,
            60,
            &[
                b"\n\x1b]8;;https://example.com\x1b\\see ",
                b"notes.md\x1b]8;;\x1b\\ then notes.md",
            ],
        );
        assert_eq!(
            t.texts(),
            [
                link(&["see notes.md"], "https://example.com"),
                link(&["notes.md"], &at("/Users/me/app/notes.md")),
            ]
        );
        // One still open while something else is linked goes on after it.
        let t = run(
            4,
            60,
            &[
                b"\n/tmp/a.md \x1b]8;id=7;https://example.com\x07see ",
                b"more",
            ],
        );
        assert_eq!(
            t.texts(),
            [
                link(&["/tmp/a.md"], &at("/tmp/a.md")),
                link(&["see more"], "https://example.com"),
            ]
        );
    }

    /// A read can end anywhere: the same links come out, and none to a piece of a name.
    #[test]
    fn a_reference_split_between_reads_is_linked_whole() {
        let s = "\n\x1b[1mWrote\x1b[22m to /Users/me/app/out/compare.html and \
                 \x1b]8;id=3;docs/x.md\x07x\x1b]8;;\x07 (docs/notes.md:12)\r\n";
        let whole = run(5, 100, &[s.as_bytes()]).texts();
        assert_eq!(whole.len(), 3, "{whole:?}");
        for cut in 0..=s.len() {
            let cut = super::super::escapes::whole_len(&s.as_bytes()[..cut]);
            let (x, y) = s.as_bytes().split_at(cut);
            assert_eq!(run(5, 100, &[x, y]).texts(), whole, "{cut}");
        }
    }

    /// `lines` as whole rows from the second one down, each frame one of them more.
    fn drawn(cols: u16, lines: &[&str]) -> Vec<Linked> {
        let rows: Vec<(u16, u16, &str)> = (1..).zip(lines).map(|(r, l)| (r, 0, *l)).collect();
        let whole = run(30, cols, &[frame(&rows).as_bytes()]).texts();
        let frames: Vec<String> = rows.iter().map(|r| frame(&[*r])).collect();
        let reads: Vec<&[u8]> = frames.iter().map(|f| f.as_bytes()).collect();
        assert_eq!(run(30, cols, &reads).texts(), whole, "a row at a time");
        whole
    }

    /// The ways Claude Code lays out broken text, 60 columns wide.
    #[test]
    fn broken_paths_are_linked_wherever_claude_code_breaks_them() {
        let path = "/Users/me/git/app/docs/superpowers/mocks/navigator-card/paywall-light.png";
        let url = at(path);
        let cases: [(&str, &[&str], &[&str]); 9] = [
            (
                "a message starting with it",
                &[
                    "⏺ /Users/me/git/app/docs/superpowers/mocks/navigator-card/pa",
                    "  ywall-light.png",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-card/pa",
                    "ywall-light.png",
                ],
            ),
            (
                "a list item, more words after it",
                &[
                    "  - See /Users/me/git/app/docs/superpowers/mocks/navigator-c",
                    "    ard/paywall-light.png for more",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-c",
                    "ard/paywall-light.png",
                ],
            ),
            (
                "a numbered item",
                &[
                    "  1. /Users/me/git/app/docs/superpowers/mocks/navigator-card",
                    "     /paywall-light.png",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-card",
                    "/paywall-light.png",
                ],
            ),
            (
                "a tool call: under its bracket",
                &[
                    "⏺ Read(/Users/me/git/app/docs/superpowers/mocks/navigator-ca",
                    "      rd/paywall-light.png)",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-ca",
                    "rd/paywall-light.png",
                ],
            ),
            (
                "a tool's output: 5 columns from the edge",
                &[
                    "  ⎿  /Users/me/git/app/docs/superpowers/mocks/navigator-",
                    "     card/paywall-light.png",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-",
                    "card/paywall-light.png",
                ],
            ),
            (
                "the prompt box: 2 columns from the edge",
                &[
                    "❯\u{a0}look at /Users/me/git/app/docs/superpowers/mocks/navigat",
                    "  or-card/paywall-light.png",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigat",
                    "or-card/paywall-light.png",
                ],
            ),
            (
                "a quote",
                &[
                    "  ▎ \"/Users/me/git/app/docs/superpowers/mocks/navigator-card",
                    "  ▎ /paywall-light.png\" they said",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-card",
                    "/paywall-light.png",
                ],
            ),
            (
                "a table's cell",
                &[
                    "  │ /Users/me/git/app/docs/superpowers/mocks/navig │ The  │",
                    "  │ ator-card/paywall-light.png                    │ mock │",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navig",
                    "ator-card/paywall-light.png",
                ],
            ),
            (
                "three rows",
                &[
                    "  Now it is at",
                    "  - /Users/me/git/app/docs/superpowers/mocks/navigator-card/",
                    "    paywall-light.png",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator-card/",
                    "paywall-light.png",
                ],
            ),
        ];
        for (what, lines, rows) in cases {
            assert_eq!(drawn(60, lines), [link(rows, &url)], "{what}");
        }
    }

    #[test]
    fn more_rows_lines_and_other_kinds_of_path() {
        // Four rows, the line number broken too.
        assert_eq!(
            drawn(
                20,
                &[
                    "  /Users/me/app/src/",
                    "  fleet/view/relink_",
                    "  and_more/rows.rs:1",
                    "  20, then"
                ]
            ),
            [link(
                &[
                    "/Users/me/app/src/",
                    "fleet/view/relink_",
                    "and_more/rows.rs:1",
                    "20"
                ],
                &at("/Users/me/app/src/fleet/view/relink_and_more/rows.rs?line=120#L120")
            )]
        );
        // Relative to the session's folder, and in the home folder.
        assert_eq!(
            drawn(
                24,
                &["  docs/superpowers/mocks", "  /navigator.html is new"]
            ),
            [link(
                &["docs/superpowers/mocks", "/navigator.html"],
                &at("/Users/me/app/docs/superpowers/mocks/navigator.html")
            )]
        );
        assert_eq!(
            drawn(24, &["  ~/git/app/docs/mocks/n", "  avigator.xyz"]),
            [link(
                &["~/git/app/docs/mocks/n", "avigator.xyz"],
                &at("/~/git/app/docs/mocks/navigator.xyz")
            )]
        );
        // A wide character that didn't fit leaves the last column free.
        assert_eq!(
            drawn(22, &["  /tmp/mocks/abc/日本", "  語のファイル.md, ok"]),
            [link(
                &["/tmp/mocks/abc/日本", "語のファイル.md"],
                &at("/tmp/mocks/abc/%E6%97%A5%E6%9C%AC%E8%AA%9E%E3%81%AE%E3%83%95%E3%82%A1%E3%82%A4%E3%83%AB.md")
            )]
        );
    }

    /// The end of one row and the start of the next that are no broken path.
    #[test]
    fn unrelated_rows_are_not_joined() {
        let whole = "/Users/me/app/mocks/a.png"; // 25 long: to the edge at 27 columns.
        let png = link(&[whole], &at(whole));
        let cases: [(&str, &[&str], &[Linked]); 9] = [
            (
                "text goes on",
                &["  /Users/me/app/mocks/a.png", "  shows it"],
                std::slice::from_ref(&png),
            ),
            (
                "a list of paths",
                &["  /Users/me/app/mocks/a.png", "  /tmp/b.png"],
                &[png.clone(), link(&["/tmp/b.png"], &at("/tmp/b.png"))],
            ),
            (
                "a new item",
                &["  - /Users/me/app/moc/a.png", "  - b.png"],
                &[
                    link(&["/Users/me/app/moc/a.png"], &at("/Users/me/app/moc/a.png")),
                    link(&["b.png"], &at("/Users/me/app/b.png")),
                ],
            ),
            (
                "either could be meant: neither",
                &["  /Users/me/app/mocks/a.png", "  b.png"],
                &[],
            ),
            (
                "a short word at the edge",
                &["  look at the mock in file", "  notes.md"],
                &[link(&["notes.md"], &at("/Users/me/app/notes.md"))],
            ),
            (
                "a folder, which would have fit on a row with the rest",
                &["  look in /Users/me/mocks", "  a.png"],
                &[link(&["a.png"], &at("/Users/me/app/a.png"))],
            ),
            (
                "a row of the same text runs further",
                &[
                    "  these are the mocks at it",
                    "  /Users/me/app/mock/dir",
                    "  a.png",
                ],
                &[link(&["a.png"], &at("/Users/me/app/a.png"))],
            ),
            (
                "the next row starts elsewhere: not known",
                &["  /Users/me/app/mocks/navig", "       ator.png"],
                &[],
            ),
            (
                "a rule",
                &["───────────────────────────", "notes.md"],
                &[link(&["notes.md"], &at("/Users/me/app/notes.md"))],
            ),
        ];
        for (what, lines, want) in cases {
            assert_eq!(drawn(27, lines), want, "{what}");
        }
        // Finishing the extension is no other file's name.
        assert_eq!(
            drawn(27, &["  /Users/me/app/mocks/it.js", "  on is new"]),
            [link(
                &["/Users/me/app/mocks/it.js", "on"],
                &at("/Users/me/app/mocks/it.json")
            )]
        );
        // The start of an extension at the edge names nothing yet.
        assert_eq!(drawn(27, &["  /Users/me/app/mocks/ab.pn"]), []);
    }

    /// A redraw sends only the cells that changed (recorded: `dark.png` over `light.png`): links
    /// follow what is then on screen, never the pieces sent.
    #[test]
    fn a_redraw_of_some_cells_links_what_is_on_screen() {
        let first = frame(&[
            (3, 2, "/tmp/mocks/paywall-coming-soon-lig"),
            (4, 2, "ht.png"),
            (6, 2, "/tmp/mocks/site-landing.png"),
        ]);
        let changed = format!(
            "{BEGIN}\r\x1b[33C\x1b[3Bdar\r\x1b[2C\x1b[1Bk.png\x1b[K\r\x1b[13C\x1b[2Bpage-\x1b[20Goad{END}"
        );
        let t = run(30, 36, &[first.as_bytes(), changed.as_bytes()]);
        assert_eq!(
            t.texts(),
            [
                link(
                    &["/tmp/mocks/paywall-coming-soon-dar", "k.png"],
                    &at("/tmp/mocks/paywall-coming-soon-dark.png")
                ),
                link(
                    &["/tmp/mocks/page-loading.png"],
                    &at("/tmp/mocks/page-loading.png")
                ),
            ]
        );
        // And go with it.
        let gone = frame(&[(3, 0, "\x1b[K"), (4, 0, "\x1b[K"), (6, 13, "\x1b[K")]);
        let t = run(
            30,
            36,
            &[first.as_bytes(), changed.as_bytes(), gone.as_bytes()],
        );
        assert_eq!(t.texts(), []);
    }

    /// Once linked, a screen that doesn't change is not drawn again.
    #[test]
    fn what_is_linked_already_is_left_alone() {
        let mut r = Relink::new(target(), n(30), n(24));
        let s = frame(&[
            (3, 2, "  /tmp/mocks/navigator"),
            (4, 2, "/tmp/a.md and /tmp/a.md"),
        ]);
        assert_ne!(r.apply(s.as_bytes()), s.as_bytes());
        let spin = frame(&[(20, 0, "✻ Thinking…")]);
        assert_eq!(r.apply(spin.as_bytes()), spin.as_bytes());
        let scroll = format!("{BEGIN}\x1b[2;15r\x1b[1S\x1b[r{END}");
        assert_eq!(
            r.apply(scroll.as_bytes()),
            scroll.as_bytes(),
            "links move along"
        );
    }

    /// Claude Code scrolls its text inside the screen: a path whose first row is gone keeps its
    /// link while the terminal still has it, and its rest drawn anew is never linked wrongly.
    #[test]
    fn a_path_scrolled_half_away_is_never_linked_wrongly() {
        let url = at("/tmp/mocks/paywall-coming-soon-light.png");
        let s = frame(&[
            (1, 2, "/tmp/mocks/paywall-coming-soon-lig"),
            (2, 2, "ht.png or so"),
        ]);
        let up = |n: u16| format!("{BEGIN}\x1b[1;20r\x1b[{n}S\x1b[r{END}");
        let both = run(30, 36, &[s.as_bytes(), up(1).as_bytes()]);
        assert_eq!(both.texts().len(), 1);
        let half = run(30, 36, &[s.as_bytes(), up(2).as_bytes()]);
        assert_eq!(half.texts(), [link(&["ht.png"], &url)]);
        // Drawn there from nothing: the first row was never seen.
        let fresh = frame(&[(0, 2, "ht.png or so"), (1, 2, "notes.md")]);
        assert_eq!(
            run(30, 36, &[fresh.as_bytes()]).texts(),
            [link(&["notes.md"], &at("/Users/me/app/notes.md"))]
        );
        // Under the message Claude Code keeps on top while scrolled up.
        let pinned = frame(&[
            (0, 0, "❯ look at /tmp/mocks/paywall-comin…"),
            (1, 2, "ht.png or so"),
        ]);
        assert_eq!(run(30, 36, &[pinned.as_bytes()]).texts(), []);
        // An absolute path is whole wherever it is.
        let top = frame(&[(0, 2, "/tmp/a.png")]);
        assert_eq!(run(30, 36, &[top.as_bytes()]).texts().len(), 1);
    }

    /// The terminal's own wrapping, without Claude Code's (a plain program's output).
    #[test]
    fn text_the_terminal_wraps_is_joined() {
        let t = run(
            5,
            20,
            &[b"\r\nsee /tmp/mocks/navigator.html now", b"\r\nok"],
        );
        assert_eq!(
            t.texts(),
            [link(
                &["/tmp/mocks/navig", "ator.html"],
                &at("/tmp/mocks/navigator.html")
            )]
        );
    }

    /// After a resize the terminal may show rows anywhere: links wait for the redraw.
    #[test]
    fn a_resize_waits_for_the_redraw() {
        let mut r = Relink::new(target(), n(24), n(80));
        r.resize(n(30), n(36));
        let mut t = Term::new(30, 36);
        t.feed(&r.apply(frame(&[(3, 2, "/tmp/a.md")]).as_bytes()));
        assert_eq!(t.texts().len(), 1, "the size it starts with is no resize");
        r.resize(n(30), n(22));
        let late = frame(&[(5, 2, "/tmp/b.md")]);
        assert_eq!(r.apply(late.as_bytes()), late.as_bytes());
        let mut t = Term::new(30, 22);
        let redraw = frame(&[(3, 0, "  /tmp/mocks/navigator"), (4, 2, "-card.html")]);
        t.feed(
            &r.apply(
                redraw
                    .replace("\x1b[?2026h", "\x1b[?2026h\x1b[2J")
                    .as_bytes(),
            ),
        );
        assert_eq!(
            t.texts(),
            [link(
                &["/tmp/mocks/navigator", "-card.html"],
                &at("/tmp/mocks/navigator-card.html")
            )]
        );
    }

    /// Cells drawn again keep every attribute, and the session's pen, its saved cursor and a
    /// cursor waiting past the last column are as it left them.
    #[test]
    fn drawing_again_changes_nothing_else() {
        let look = "\x1b[1;3;9;4:3;38;5;120;48:2::1:2:3;58;2;9;8;7m";
        let s = format!("\r\n{look}/tmp/a\x1b[0;7;95m.md\x1b[2;104m");
        let mut r = Relink::new(target(), n(4), n(20));
        let out = String::from_utf8(r.apply(s.as_bytes())).unwrap();
        let paint = out.strip_prefix(&s).unwrap();
        let open = format!("\x1b]8;id=pt0;{}\x1b\\", at("/tmp/a.md"));
        assert_eq!(
            paint,
            format!(
                "\x1b[?2026h\x1b[2;1H\x1b[0;1;3;9;4:3;38;5;120;48;2;1;2;3;58;2;9;8;7m{open}/tmp/a\
                 \x1b]8;;\x1b\\\x1b[2;7H\x1b[0;7;95m{open}.md\x1b]8;;\x1b\\\
                 \x1b[2;10H\x1b[0;2;7;95;104m\x1b[?2026l"
            )
        );
        // `run` checks the picture and the cursor after each read.
        run(4, 9, &[b"\r\n/tmp/a.md", b"next"]);
        run(4, 30, &[b"\r\n\x1b[31m\x1b7\x1b[32m/tmp/a.md", b"\x1b8xy"]);
        run(3, 9, &["/tmp/日.md\r\n/tmp/b.md/tmp/c.md".as_bytes(), b"x"]);
        run(
            4,
            30,
            &[
                b"\x1b[?1049h\x1b[31m/tmp/a.md",
                b"\x1b[?1049l b",
                b"\x1bc/tmp/b.md",
            ],
        );
    }

    /// Where a cell drawn again could land in another column or look otherwise, none is.
    #[test]
    fn nothing_is_drawn_where_it_could_go_wrong() {
        let whole = |s: &str| assert_eq!(raw(s), s);
        whole("\n⚠\u{fe0f} see /tmp/a.md");
        assert_eq!(
            found("⚠\u{fe0f}\x1b[4Gsee /tmp/a.md").len(),
            1,
            "the cursor was placed"
        );
        whole("\n\x1b[?6h/tmp/a.md");
        whole("\n\x1b(0/tmp/a.md");
        whole("\n\x1b[4h/tmp/a.md");
    }
}
