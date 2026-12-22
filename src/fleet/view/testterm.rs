//! A terminal for tests that is not the one the view models: Alacritty's.

use std::num::NonZeroU16;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::{Color, Processor};

use super::escapes::pieces;
use super::relay::{SYNC_BEGIN, SYNC_END};

pub fn n(v: u16) -> NonZeroU16 {
    NonZeroU16::new(v).unwrap()
}

struct Size(usize, usize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.0
    }
    fn screen_lines(&self) -> usize {
        self.0
    }
    fn columns(&self) -> usize {
        self.1
    }
}

struct Quiet;

impl EventListener for Quiet {
    fn send_event(&self, _: Event) {}
}

pub struct Term {
    term: alacritty_terminal::Term<Quiet>,
    parser: Processor,
    /// Cells painted outside a synchronized frame would flicker.
    in_frame: bool,
}

/// How a cell, or the pen, looks.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub text: String,
    fg: Color,
    bg: Color,
    under: Option<Color>,
    flags: Flags,
}

fn look(c: &Cell) -> Look {
    let mut text = String::from(if c.c == '\t' { ' ' } else { c.c });
    text.extend(c.zerowidth().unwrap_or_default());
    Look {
        text,
        fg: c.fg,
        bg: c.bg,
        under: c.underline_color(),
        // Only a mark for copying a row the terminal itself wrapped, and for the blank before a
        // wide character; drawing the cell again takes it off.
        flags: c.flags - Flags::WRAPLINE - Flags::LEADING_WIDE_CHAR_SPACER,
    }
}

/// All there is to see, links aside, and what the next character would do.
#[derive(Debug, PartialEq)]
pub struct Picture {
    pub rows: Vec<Vec<Look>>,
    pub cursor: (u16, u16),
    pub wraps: bool,
    pub pen: Look,
    /// The pen draws a link (to where is changed on the way).
    pub pen_link: bool,
    pub mode: TermMode,
}

/// A link's text on each of its rows, and its URL.
pub type Linked = (Vec<String>, String);

/// A link on screen: its URL, `id`, and text on each row it is on.
#[derive(Clone, Debug, PartialEq)]
pub struct On {
    pub url: String,
    pub id: String,
    pub rows: Vec<(u16, u16, String)>,
}

impl Term {
    pub fn new(rows: u16, cols: u16) -> Term {
        let config = Config {
            scrolling_history: 0,
            ..Config::default()
        };
        Term {
            term: alacritty_terminal::Term::new(config, &Size(rows.into(), cols.into()), Quiet),
            parser: Processor::new(),
            in_frame: false,
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.term.resize(Size(rows.into(), cols.into()));
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for p in pieces(bytes) {
            // Alacritty would hold a frame back until its end.
            if p == SYNC_BEGIN {
                assert!(!self.in_frame, "a frame inside a frame ends it early");
                self.in_frame = true;
            } else if p == SYNC_END {
                self.in_frame = false;
            } else {
                self.parser.advance(&mut self.term, p);
            }
        }
    }

    /// Whether a row cut at `cols` would end in half a wide character. (Alacritty then blanks the
    /// cell before that when it is drawn over.)
    pub fn cuts_wide(&self, cols: u16) -> bool {
        let grid = self.term.grid();
        let last = usize::from(cols) - 1;
        last < grid.columns()
            && (0..grid.screen_lines()).any(|r| {
                let cell = &grid[Line(r as i32)][Column(last)];
                cell.flags.contains(Flags::WIDE_CHAR)
            })
    }

    pub fn picture(&self) -> Picture {
        let grid = self.term.grid();
        let rows = (0..grid.screen_lines())
            .map(|r| {
                (0..grid.columns())
                    .map(|c| look(&grid[Line(r as i32)][Column(c)]))
                    .collect()
            })
            .collect();
        let c = &grid.cursor;
        Picture {
            rows,
            cursor: (c.point.line.0 as u16, c.point.column.0 as u16),
            wraps: c.input_needs_wrap,
            pen: look(&c.template),
            pen_link: c.template.hyperlink().is_some(),
            mode: *self.term.mode(),
        }
    }

    pub fn links(&self) -> Vec<On> {
        let grid = self.term.grid();
        let mut out: Vec<On> = Vec::new();
        for r in 0..grid.screen_lines() {
            let mut next = None;
            for c in 0..grid.columns() {
                let cell = &grid[Line(r as i32)][Column(c)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    next = next.map(|n| n + 1);
                    continue;
                }
                let Some(link) = cell.hyperlink() else {
                    continue;
                };
                let (row, col, text) = (r as u16, c as u16, look(cell).text);
                let same = |o: &&mut On| o.url == link.uri() && o.id == link.id();
                match out.iter_mut().rev().find(same) {
                    Some(o) if next == Some(c) && o.rows.last().unwrap().0 == row => {
                        o.rows.last_mut().unwrap().2.push_str(&text);
                    }
                    Some(o) => o.rows.push((row, col, text)),
                    None => out.push(On {
                        url: link.uri().to_owned(),
                        id: link.id().to_owned(),
                        rows: vec![(row, col, text)],
                    }),
                }
                next = Some(c + 1);
            }
        }
        out
    }

    /// Each link's text on its rows, and its URL.
    pub fn texts(&self) -> Vec<Linked> {
        self.links()
            .into_iter()
            .map(|l| (l.rows.into_iter().map(|r| r.2).collect(), l.url))
            .collect()
    }
}
