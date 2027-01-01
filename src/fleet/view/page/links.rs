//! The file paths in the page's questions, sessions' words and plans, as links to those files, as a
//! session's own box has them ([`super::super::relink`]).
//!
//! The page wraps its text itself, so nothing is guessed from the screen: paths are found in the text
//! before it is broken into rows, and each of their characters is marked. A mark travels with its span
//! through wrapping, cutting and folding, so a path over several rows is one link, and one that is cut
//! short still opens the whole file. [`take`] turns the marks of the lines in sight into links and
//! removes them: the page looks as it did.

use std::ops::Range;
use std::sync::LazyLock;

use ratatui::style::Color;
use ratatui::text::{Line, Span};
use regex::Regex;
use unicode_width::UnicodeWidthStr;

use super::super::app::App;
use super::super::links::{self, Target};
use super::super::ui::Link;

/// So far ahead in the text a row's next character is looked for: past marks that went.
const GONE: usize = 8;

static MARKDOWN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[([^\]\n]{1,500})\]\(<?([^)\n]*?)>?\)").expect("it is tested"));

/// A link on characters `.0` of a text, and the number of its address.
pub type Found = Vec<(Range<usize>, u32)>;

/// Where the files are that the text being drawn names.
pub struct Files<'a> {
    pub app: &'a App,
    /// The session that wrote it; without one nothing is a link.
    pub session: Option<&'a str>,
    /// The addresses, by their numbers.
    pub urls: &'a mut Vec<String>,
}

impl Files<'_> {
    /// The paths in `text`, as it stands there.
    pub fn text(&mut self, text: &str) -> Found {
        let Some(session) = self.session else {
            return Vec::new();
        };
        let Some(s) = super::data::session(self.app, session) else {
            return Vec::new();
        };
        // Whether there is any, before a link server is started for its session.
        let any = Target {
            base: Some(String::new()),
            cwd: s.info.cwd.clone(),
        };
        if links::refs(text, &any).is_empty() {
            return Vec::new();
        }
        let Some(target) = self.app.link_target(s) else {
            return Vec::new();
        };
        let mut found: Vec<(usize, usize, String)> = links::refs(text, &target);
        // `[name](path)`: a name that looks like another file than the address is none of it.
        for c in MARKDOWN.captures_iter(text) {
            let (Some(name), Some(to)) = (c.get(1), c.get(2)) else {
                continue;
            };
            let Some((url, _)) = links::address(to.as_str(), &target) else {
                continue;
            };
            found.retain(|(at, _, its)| !name.range().contains(at) || *its == url);
        }
        let chars = |byte: usize| text[..byte].chars().count();
        (found.into_iter())
            .filter_map(|(at, len, url)| {
                let mark = self.mark_of(url)?;
                Some((chars(at)..chars(at + len), mark))
            })
            .collect()
    }

    /// The link that the name of `[name](to)` stands for, where only the name is shown; none for
    /// what isn't a path.
    pub fn address(&mut self, to: &str) -> Option<u32> {
        let s = super::data::session(self.app, self.session?)?;
        let bare = to.split('#').next().unwrap_or_default();
        let any = Target {
            base: Some(String::new()),
            cwd: s.info.cwd.clone(),
        };
        let whole = |(at, len, _): &(usize, usize, String)| *at == 0 && *len == bare.len();
        if !links::refs(bare, &any).first().is_some_and(whole) {
            return None;
        }
        let target = self.app.link_target(s)?;
        let (url, _) = links::address(to, &target)?;
        self.mark_of(url)
    }

    /// The number of `url`. A session on this machine may name a file that is on another: that one
    /// is asked for through the fleet server, which looks for it there.
    fn mark_of(&mut self, url: String) -> Option<u32> {
        let away = || {
            let path = url.strip_prefix("file://")?;
            let path = links::decode(path.split(['?', '#']).next()?.as_bytes())?;
            let path = String::from_utf8(path).ok()?;
            if std::path::Path::new(&path).exists() {
                return None;
            }
            let s = super::data::session(self.app, self.session?)?;
            let links = self.app.links.as_ref()?;
            let target = links.target(&s.machine, &s.info.session_id, &s.info.cwd)?;
            links::address(&path, &target).map(|(url, _)| url)
        };
        let url = away().unwrap_or(url);
        let n = match self.urls.iter().position(|u| *u == url) {
            Some(n) => n,
            None => {
                self.urls.push(url);
                self.urls.len() - 1
            }
        };
        u32::try_from(n).ok().filter(|n| *n < 1 << 24)
    }
}

/// A mark is a span's underline colour, which the page has no other use for.
pub fn mark(n: u32) -> Color {
    let [_, r, g, b] = n.to_be_bytes();
    Color::Rgb(r, g, b)
}

fn number(mark: Option<Color>) -> Option<usize> {
    match mark? {
        Color::Rgb(r, g, b) => Some(u32::from_be_bytes([0, r, g, b]) as usize),
        _ => None,
    }
}

/// Mark the characters `found` of the text that `spans` make together.
pub fn put(spans: &mut Vec<Span<'static>>, found: &[(Range<usize>, u32)]) {
    if found.is_empty() {
        return;
    }
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut i = 0;
    for s in spans.drain(..) {
        let mut piece = String::new();
        let mut its = None;
        let mut push = |piece: &mut String, its: Option<u32>| {
            let style = match its {
                Some(n) => s.style.underline_color(mark(n)),
                None => s.style,
            };
            if !piece.is_empty() {
                out.push(Span::styled(std::mem::take(piece), style));
            }
        };
        for c in s.content.chars() {
            let now = found.iter().find(|(r, _)| r.contains(&i)).map(|(_, n)| *n);
            if now != its {
                push(&mut piece, its);
                its = now;
            }
            piece.push(c);
            i += 1;
        }
        push(&mut piece, its);
    }
    *spans = out;
}

/// Mark in `rows` what is `found` in `source`, the text they are broken from: they have its
/// characters in its order, without blanks and some marks, and maybe a `…` where they are cut.
pub fn carry(rows: &mut [Vec<Span<'static>>], source: &str, found: &[(Range<usize>, u32)]) {
    if found.is_empty() {
        return;
    }
    let source: Vec<(usize, char)> = (source.chars().enumerate())
        .filter(|(_, c)| !c.is_whitespace())
        .collect();
    let mut next = 0;
    for row in rows {
        let mut marks: Found = Vec::new();
        let chars = row.iter().flat_map(|s| s.content.chars());
        for (i, c) in chars.enumerate().filter(|(_, c)| !c.is_whitespace()) {
            let ahead = source[next..].iter().take(GONE);
            let Some(k) = ahead.into_iter().position(|(_, s)| *s == c) else {
                continue;
            };
            let at = source[next + k].0;
            next += k + 1;
            if let Some((_, n)) = found.iter().find(|(r, _)| r.contains(&at)) {
                marks.push((i..i + 1, *n));
            }
        }
        put(row, &marks);
    }
}

/// The links of the marked characters in `lines`, which are drawn from the screen's top left, and
/// the lines without their marks.
pub fn take(lines: &mut [Line<'static>], urls: &[String], width: usize) -> Vec<Link> {
    let mut out = Vec::new();
    for (y, line) in lines.iter_mut().enumerate() {
        let mut x = 0;
        for s in &mut line.spans {
            let wide = s.content.width();
            let url = number(s.style.underline_color).and_then(|n| urls.get(n));
            if let Some(url) = url.filter(|_| x + wide <= width && wide > 0) {
                out.push(Link {
                    x: x as u16,
                    y: y as u16,
                    text: s.content.to_string(),
                    url: url.clone(),
                    fg: None,
                    bold: false,
                });
            }
            if url.is_some() {
                s.style.underline_color = None;
            }
            x += wide;
        }
    }
    out
}
