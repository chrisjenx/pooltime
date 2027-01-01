//! The links in a session's output on its way to the terminal ([`Relink`]).
//!
//! Claude Code draws a screen, not a text: it places words with cursor moves, breaks a long path
//! over rows, and on a redraw sends only the cells that changed, so what looks like a file name
//! in the bytes may be the middle of one. So the output goes on as it is, a model of the screen
//! follows it ([`super::mirror`]), and at the end of each frame the file references are looked
//! for on that screen ([`super::wrapped`]). Cells whose link should change are then drawn again
//! as they are, with the new link, inside the same frame: before its end marker, or in one of our
//! own. Where the model isn't sure of the screen, nothing is.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;

use super::escapes::pieces;
use super::links::{link_path, osc8_uri, terminator_len, Target};
use super::mirror::{coded, Link, Mirror, Pen};
use super::relay::{SYNC_BEGIN, SYNC_END};
use super::wrapped::{self, Row, FENCE};

const CLOSE: &[u8] = b"\x1b]8;;\x1b\\";

/// A session's output on its way to the terminal, its file references pointed at a [`Target`]:
/// `file://` hyperlinks and hyperlinks to relative or absolute paths are pointed at it, and file
/// paths on screen become hyperlinks to it, the rows of a broken one a single link (OSC 8's
/// `id`). Everything else, and the text of the session's own links, stays as it is (a "repeat
/// the last character" is sent as those characters: the last one may be ours).
pub struct Relink {
    target: Target,
    mirror: Mirror,
    /// The session's own synchronized frame is open.
    in_frame: bool,
    /// The screen's rows as last read, and our links on each.
    rows: Vec<Row>,
    placed: Vec<Vec<u32>>,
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
            mirror: Mirror::new(rows, cols),
            in_frame: false,
            rows: Vec::new(),
            placed: Vec::new(),
        }
    }

    /// The terminal has another size now. It may have moved its rows in a way of its own, so a
    /// row is linked again once the session erased or drew all of it.
    pub fn resize(&mut self, rows: NonZeroU16, cols: NonZeroU16) {
        self.mirror.resize(rows, cols);
        self.rows.clear();
    }

    /// The screen was cleared and its modes reset, for another attach.
    pub fn restart(&mut self) {
        let (rows, cols) = self.mirror.size();
        *self = Relink::new(self.target.clone(), rows, cols);
    }

    /// `out` (whole escape sequences and characters) as it goes to the terminal.
    pub fn apply(&mut self, out: &[u8]) -> Vec<u8> {
        let mut res = Vec::with_capacity(out.len() + 64);
        for piece in pieces(out) {
            if piece[0] != 0x1b {
                self.mirror.text(piece);
                res.extend_from_slice(piece);
            } else if piece == SYNC_BEGIN {
                self.in_frame = true;
                res.extend_from_slice(piece);
            } else if piece == SYNC_END {
                if std::mem::take(&mut self.in_frame) {
                    res.extend(self.paint());
                }
                res.extend_from_slice(piece);
            } else if let Some(uri) = osc8_uri(piece) {
                let seq = self.pointed(piece, uri);
                self.mirror.set_link(if uri.is_empty() {
                    Link::None
                } else {
                    Link::Theirs(seq.clone())
                });
                res.extend(seq);
            } else {
                match self.mirror.escape(piece) {
                    Some(instead) => res.extend(instead),
                    None => res.extend_from_slice(piece),
                }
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

    /// Draw again the cells whose link is not what it should be; nothing when all are right.
    fn paint(&mut self) -> Vec<u8> {
        if !self.mirror.touched() || !self.mirror.steady() {
            return Vec::new();
        }
        let (row, col) = self.mirror.cursor();
        let cols = self.mirror.size().1.get();
        // Past the last column, where the next character starts a new row, the cursor only gets
        // back by drawing that column's.
        let mut last = None;
        if col >= cols {
            let at = (0..2).find_map(|n| {
                let c = self.mirror.cell(row, cols - 1 - n)?;
                (c.sure && c.width == n + 1 && !c.text.is_empty()).then_some(cols - 1 - n)
            });
            last = at;
            if at.is_none() {
                return Vec::new();
            }
        }
        let runs = self.runs();
        if runs.is_empty() {
            return Vec::new();
        }
        // The same again in the model, in its colours.
        let mut coded = Vec::new();
        let mut out = Vec::new();
        let pen = self.mirror.pen();
        if pen.link != 0 {
            out.extend_from_slice(CLOSE);
        }
        for r in &runs {
            self.draw(r, &mut out, &mut coded);
        }
        self.mirror.drawn(&coded);
        coded.clear();
        match last.and_then(|at| Some((at, self.mirror.cell(row, at)?))) {
            Some((at, cell)) => {
                let last = Run {
                    row,
                    col: at,
                    text: cell.text.to_owned(),
                    pen: cell.pen,
                };
                self.draw(&last, &mut out, &mut coded);
            }
            None => {
                let place = format!("\x1b[{};{}H", row + 1, col + 1);
                out.extend_from_slice(place.as_bytes());
                coded.extend_from_slice(place.as_bytes());
            }
        }
        self.mirror.drawn(&coded);
        self.mirror.tidy();
        if let Some(style) = self.mirror.styles.get(pen.style) {
            out.extend(style.sequence());
        }
        if let Some(Link::Theirs(open)) = self.mirror.links.get(pen.link) {
            out.extend_from_slice(open);
        }
        out
    }

    fn draw(&self, r: &Run, out: &mut Vec<u8>, model: &mut Vec<u8>) {
        let place = format!("\x1b[{};{}H", r.row + 1, r.col + 1);
        out.extend_from_slice(place.as_bytes());
        if let Some(style) = self.mirror.styles.get(r.pen.style) {
            out.extend(style.sequence());
        }
        match self.mirror.links.get(r.pen.link) {
            None | Some(Link::None) => out.extend_from_slice(r.text.as_bytes()),
            Some(Link::Theirs(open)) => {
                out.extend([open, r.text.as_bytes(), CLOSE].concat());
            }
            Some(Link::Ours { url, n, .. }) => {
                out.extend(format!("\x1b]8;id=pt{n};{url}\x1b\\{}", r.text).into_bytes());
                out.extend_from_slice(CLOSE);
            }
        }
        model.extend_from_slice(place.as_bytes());
        model.extend(coded(r.pen));
        model.extend_from_slice(r.text.as_bytes());
    }

    /// Read the rows that changed; the rows (first, last) whose links that can change.
    fn read(&mut self) -> Option<(usize, usize)> {
        let (rows, cols) = self.mirror.size();
        let mut touched = self.mirror.take_touched();
        let rows = usize::from(rows.get());
        if self.rows.len() != rows {
            self.rows = (0..rows).map(|_| Row::default()).collect();
            self.placed = vec![Vec::new(); rows];
            touched.fill(true);
        }
        for (r, _) in touched.iter().enumerate().filter(|(_, t)| **t) {
            self.rows[r] = self.row(r as u16, cols.get());
        }
        let first = touched.iter().position(|&t| t)?;
        let last = touched.iter().rposition(|&t| t)?;
        Some(wrapped::around(&self.rows, first, last))
    }

    fn row(&self, row: u16, cols: u16) -> Row {
        let mut out = Row::default();
        for cell in (0..cols).filter_map(|c| self.mirror.cell(row, c)) {
            let theirs = matches!(self.mirror.links.get(cell.pen.link), Some(Link::Theirs(_)));
            let fence = !cell.sure || (theirs && !cell.text.is_empty());
            out.push(if fence { FENCE } else { cell.text }, cell.width);
        }
        out.finish(cols, self.mirror.wrapped(row));
        out
    }

    /// The cells whose link should change, with the one they should have.
    fn runs(&mut self) -> Vec<Run> {
        let Some((first, last)) = self.read() else {
            return Vec::new();
        };
        let kept = |at: &[(usize, u16, u16)]| match self.mirror.links.get(self.link_of(at)?)? {
            Link::Ours { url, text, .. } => Some((text.clone(), url.clone())),
            _ => None,
        };
        let found = wrapped::refs(&self.rows, (first, last), true, &self.target, &kept);
        let mut used: HashSet<u32> = self
            .placed
            .iter()
            .enumerate()
            .filter(|(r, _)| !(first..=last).contains(r))
            .flat_map(|(_, ids)| ids.iter().copied())
            .collect();
        // A reference already linked right keeps its link, whichever number that has.
        let ids: Vec<Option<u32>> = found
            .iter()
            .map(|r| {
                let id = self.link_of(&r.at)?;
                let same = matches!(self.mirror.links.get(id),
                    Some(Link::Ours { url, text, .. }) if *url == r.url && *text == r.text);
                (same && used.insert(id)).then_some(id)
            })
            .collect();
        for placed in &mut self.placed[first..=last] {
            placed.clear();
        }
        let cols = usize::from(self.mirror.size().1.get());
        let mut want = vec![0u32; (last + 1 - first) * cols];
        // Where to go on looking for a number of its own, for each file.
        let mut next: HashMap<(String, String), usize> = HashMap::new();
        for (r, id) in found.into_iter().zip(ids) {
            let id = id.unwrap_or_else(|| {
                let n = next.entry((r.url.clone(), r.text.clone())).or_default();
                loop {
                    let id = self.mirror.links.id(Link::Ours {
                        url: r.url.clone(),
                        text: r.text.clone(),
                        n: *n,
                    });
                    *n += 1;
                    if used.insert(id) {
                        break id;
                    }
                }
            });
            for (row, from, to) in r.at {
                self.placed[row].push(id);
                let at = (row - first) * cols;
                want[at + usize::from(from)..at + usize::from(to)].fill(id);
            }
        }
        let mut runs: Vec<Run> = Vec::new();
        for row in first..=last {
            let mut next = None;
            for col in 0..cols {
                let cell = self.mirror.cell(row as u16, col as u16);
                let Some(cell) = cell.filter(|c| c.sure && !c.text.is_empty()) else {
                    continue;
                };
                let link = want[(row - first) * cols + col];
                let theirs = matches!(self.mirror.links.get(cell.pen.link), Some(Link::Theirs(_)));
                if cell.pen.link == link || theirs {
                    continue;
                }
                let pen = Pen { link, ..cell.pen };
                match runs.last_mut() {
                    Some(r) if next == Some(col) && r.pen == pen => r.text.push_str(cell.text),
                    _ => runs.push(Run {
                        row: row as u16,
                        col: col as u16,
                        text: cell.text.to_owned(),
                        pen,
                    }),
                }
                next = Some(col + usize::from(cell.width));
            }
        }
        runs
    }

    /// What the cell at `row`, `col` links to, as a web address: our link, the session's own, or
    /// an address in plain text; or the session's own link with pooltime's scheme
    /// ([`super::clicks::is_own`]). None where the model isn't sure of the screen.
    pub fn url_at(&self, row: u16, col: u16) -> Option<String> {
        let (rows, cols) = self.mirror.size();
        if row >= rows.get() || col >= cols.get() || !self.mirror.steady() {
            return None;
        }
        // The second half of a wide character has the first's link.
        let cell = self
            .mirror
            .cell(row, col)
            .or_else(|| self.mirror.cell(row, col.checked_sub(1)?))
            .filter(|c| c.sure)?;
        let url = match self.mirror.links.get(cell.pen.link) {
            Some(Link::Ours { url, .. }) => url.clone(),
            Some(Link::Theirs(seq)) => String::from_utf8(osc8_uri(seq)?.to_vec()).ok()?,
            _ => self.row(row, cols.get()).web_url_at(col)?.to_owned(),
        };
        (super::ui::safe_url(&url) || super::clicks::is_own(&url)).then_some(url)
    }

    /// The link all the cells `at` (row, from, to) carry.
    fn link_of(&self, at: &[(usize, u16, u16)]) -> Option<u32> {
        let mut links = at.iter().flat_map(|&(row, from, to)| {
            (from..to).filter_map(move |c| Some(self.mirror.cell(row as u16, c)?.pen.link))
        });
        let first = links.next()?;
        links.all(|l| l == first).then_some(first)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testterm::{n, Linked, Term};
    use super::*;

    const BASE: &str = "http://127.0.0.1:9/t/mini/s-1";
    /// The folder of the paths Claude Code was recorded drawing, 93 characters long.
    const MOCKS: &str = "/Users/me/git/app/.claude/worktrees/agent-x/docs/superpowers/mocks/\
                         2026-12-21-navigator-card/";
    /// How Claude Code starts and ends a frame (its cursor parked on the bottom rows).
    const BEGIN: &str = "\x1b[?2026h\x1b[H";
    const END: &str = "\x1b[30;1H\x1b[28;3H\x1b[?2026l";

    fn target() -> Target {
        Target {
            base: Some(BASE.into()),
            cwd: "/Users/me/app".into(),
        }
    }

    fn at(path: &str) -> String {
        format!("{BASE}{path}")
    }

    /// The session's output `reads` through a [`Relink`] on a terminal, whose picture and cursor
    /// are checked against the same output without it after each read.
    fn run(rows: u16, cols: u16, reads: &[&[u8]]) -> Term {
        let mut r = Relink::new(target(), n(rows), n(cols));
        let mut t = Term::new(rows, cols);
        let mut plain = Term::new(rows, cols);
        for read in reads {
            t.feed(&r.apply(read));
            plain.feed(read);
            assert_eq!(t.picture(), plain.picture());
        }
        t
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
            assert!(links[0].id.starts_with("pt"), "one link to the terminal");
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

    #[test]
    fn a_cell_says_what_it_links_to() {
        let mut r = Relink::new(target(), n(6), n(60));
        let own = "\x1b]8;;https://example.com/pr/7\x1b\\#7\x1b]8;;\x1b\\";
        let mail = "\x1b]8;;mailto:me@example.com\x1b\\me\x1b]8;;\x1b\\";
        r.apply(
            format!(
                "see docs/a.md now\r\n{own} {mail}\r\n(at https://example.com/x_(y)). ok\r\n\
                 a long one that is cut by the edge https://example.com/abc\r\nplain"
            )
            .as_bytes(),
        );
        let ours = r.url_at(0, 5).unwrap();
        assert!(ours.ends_with("docs/a.md"), "{ours}");
        assert_eq!(r.url_at(0, 1), None);
        assert_eq!(r.url_at(1, 1).as_deref(), Some("https://example.com/pr/7"));
        assert_eq!(r.url_at(1, 4), None, "only web addresses are opened");
        let text = Some("https://example.com/x_(y)");
        assert_eq!(r.url_at(2, 4).as_deref(), text);
        assert_eq!(r.url_at(2, 28).as_deref(), text);
        assert_eq!(r.url_at(2, 29), None, "the bracket around it");
        assert_eq!(r.url_at(2, 1), None);
        assert_eq!(r.url_at(3, 40), None, "it may go on in the next row");
        assert_eq!(r.url_at(4, 2), None);
        assert_eq!(r.url_at(9, 99), None);
        let to = "pooltime://session/0a1b-2c";
        let link = osc8(to, "fix the login");
        let out = r.apply(format!("\x1b[6;1H{link} {to}").as_bytes());
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(&link), "kept as it is");
        assert_eq!(r.url_at(5, 3).as_deref(), Some(to));
        assert_eq!(r.url_at(5, 20), None, "only a link, never plain text");
    }

    #[test]
    fn a_web_address_in_the_text_is_opened_whole_or_not_at_all() {
        let at = |line: &str, on: &str| {
            let mut r = Relink::new(target(), n(2), n(80));
            r.apply(line.as_bytes());
            let col = line[..line.find(on).unwrap()].chars().count();
            r.url_at(0, col as u16)
        };
        let (a, b) = (Some("https://a.com/x"), Some("https://b.com/y"));
        for line in [
            "[https://a.com/x](https://b.com/y)",
            "https://a.com/x,https://b.com/y",
            "(https://a.com/x) **https://b.com/y**",
        ] {
            assert_eq!(at(line, "a.com").as_deref(), a, "{line}");
            assert_eq!(at(line, "b.com").as_deref(), b, "{line}");
        }
        for line in [
            "requests.get('https://a.com/x').json()",
            "f('https://a.com/x',timeout=3)",
            "[https://a.com/x](./r)",
        ] {
            assert_eq!(at(line, "a.com").as_deref(), a, "{line}");
        }
        let inner = "https://a.com/?to=https://b.com/y";
        assert_eq!(at(inner, "b.com").as_deref(), Some(inner));
        assert_eq!(at("https://a.com/ab… x", "a.com"), None, "cut short");
        // A table's column: it may go on in the next row of it.
        assert_eq!(at("│ https://a.com/x │ more │", "a.com"), None);
        assert_eq!(
            at("│ https://a.com/x        │ more │", "a.com").as_deref(),
            a
        );
        assert_eq!(at("é https://a.com/x é", "a.com").as_deref(), a);
        assert_eq!(at("see https:// there", "https"), None);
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
        // The line, as sessions write it too.
        for (link, line) in [
            ("src/a.rs:12", 12),
            ("src/a.rs:12:5", 12),
            ("/Users/me/app/src/a.rs:12", 12),
            ("src/a.rs#L12-L20", 12),
            ("src/a.rs#L12C3", 12),
        ] {
            let want = at(&format!("/Users/me/app/src/a.rs?line={line}#L{line}"));
            assert_eq!(raw(&osc8(link, "a")), osc8(&want, "a"), "{link}");
        }
        let want = at("/Users/me/app/relay.rs?line=7#L7");
        assert_eq!(raw(&osc8("relay.rs:7", "a")), osc8(&want, "a"));
        for other in [
            "tel:5551234",
            "localhost:3000",
            "example.com:8080",
            "https://a.b:80",
        ] {
            let l = osc8(other, "a");
            assert_eq!(raw(&l), l, "{other} is no file");
        }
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
                    "  ⎿  /Users/me/git/app/docs/superpowers/mocks/navigator",
                    "     -card/paywall-light.png",
                ],
                &[
                    "/Users/me/git/app/docs/superpowers/mocks/navigator",
                    "-card/paywall-light.png",
                ],
            ),
            (
                "the prompt box: 2 columns from the edge",
                &[
                    "────────────────────────────────────────────────────────────",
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

    /// Links and looks no cell has any more are dropped, the session's and ours.
    #[test]
    fn links_gone_from_the_screen_are_forgotten() {
        let mut r = Relink::new(target(), n(4), n(60));
        let long = "x".repeat(4096);
        for i in 0..5000 {
            let s = format!(
                "\x1b[1;1H\x1b[38;5;{}m\x1b[48;2;1;{};{}m\x1b]8;;https://example.com/{i}/{long}\x1b\\here\
                 \x1b]8;;\x1b\\\x1b[2;1H/tmp/{i}.md\x1b[K",
                i % 256,
                i / 256,
                i % 256
            );
            r.apply(s.as_bytes());
            assert!(r.mirror.links.len() <= 1025 && r.mirror.styles.len() <= 1025);
        }
    }

    /// Only the rows that a change may matter to are looked at again.
    #[test]
    fn rows_that_did_not_change_are_not_searched() {
        let mut r = Relink::new(target(), n(40), n(80));
        let mut rows = vec![(0, 0, "⏺ Files:")];
        rows.extend((2..30).map(|i| (i, 2, "/tmp/a.md and /tmp/b.md")));
        rows.extend([(31, 0, "✻ Thinking…"), (33, 0, "──────"), (34, 0, "❯ hm")]);
        r.apply(frame(&rows).as_bytes());
        let mut seen = |s: &str| {
            for p in pieces(s.as_bytes()) {
                match p[0] {
                    0x1b => drop(r.mirror.escape(p)),
                    _ => r.mirror.text(p),
                }
            }
            r.read()
        };
        assert_eq!(seen("\x1b[H"), None);
        assert_eq!(seen("\x1b[32;1H✶"), Some((31, 32)));
        assert_eq!(seen("\x1b[35;5Hx"), Some((33, 39)));
        // The whole block, for the rows of one say how wide its text is.
        assert_eq!(seen("\x1b[20;5Hx"), Some((2, 30)));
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
