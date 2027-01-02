//! The file paths in the page's questions, sessions' words and plans, as links to those files, as a
//! session's own box has them ([`super::super::relink`]).
//!
//! The page wraps its text itself, so nothing is guessed from the screen: paths are found in the text
//! before it is broken into rows, and each of their characters is marked. A mark travels with its span
//! through wrapping, cutting and folding, so a path over several rows is one link, and one that is cut
//! short still opens the whole file. [`take`] turns the marks of the lines in sight into links and
//! removes them: the page looks as it did.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::app::App;
use super::super::links::{self, Target};
use super::super::ui::Link;
use super::super::wrapped;
use super::message::NONE;
use crate::fleet::proto::FleetSession;

/// So far ahead in the text a row's next character is looked for: past marks that went.
const GONE: usize = 8;
/// So many texts' paths are kept before they are looked for anew.
const KEPT: usize = 20_000;

/// A link on characters `.0` of a text, and the number of its address.
pub type Found = Vec<(Range<usize>, u32)>;
/// The paths of a text: their characters, and their address under a link server at no address.
type Paths = Arc<Vec<(Range<usize>, String)>>;

/// What was found before. Every frame draws all of the page, and a long text takes a while to search.
#[derive(Clone, Debug, Default)]
pub struct Cache {
    /// By the session's folder and the text.
    found: HashMap<(String, String), Paths>,
    /// A `file://` address, and what opens that file.
    opens: HashMap<String, String>,
}

/// An address with the session whose words name it.
pub type Url = (String, String);

/// Where the files are that the text being drawn names.
pub struct Files<'a> {
    pub app: &'a App,
    /// The session that wrote it; without one nothing is a link.
    pub session: Option<&'a str>,
    /// The addresses, by their numbers.
    pub urls: &'a mut Vec<Url>,
}

/// A link server at no address: what it would add is all that is the path's own.
fn nowhere(cwd: &str) -> Target {
    Target {
        base: Some(String::new()),
        cwd: cwd.to_owned(),
    }
}

/// The paths in `text`, for a session in `cwd`.
fn search(text: &str, cwd: &str) -> Vec<(Range<usize>, String)> {
    // A quote ends no path, and the page puts its own around what was said.
    let text = text.replace(['“', '”', '‘', '’'], " ");
    let b = text.as_bytes();
    // What stands in a web address is none: `http://localhost:8080/a.html`.
    let in_address = |at: usize| {
        let word = text[..at].rsplit(char::is_whitespace).next();
        word.is_some_and(|w| w.contains("://"))
    };
    // `[name](address)` as it was written: a name that stands for something else is none of it.
    let stands_for_another = |at: usize, len: usize| {
        links::file_ref(&b[at..], cwd)
            .is_some_and(|f| wrapped::names_another(b, (at, at + len), &f, cwd, &String::new))
    };
    let (mut byte, mut chars) = (0, 0);
    let mut out = Vec::new();
    for (at, len, url) in links::refs(&text, &nowhere(cwd)) {
        if in_address(at) || stands_for_another(at, len) {
            continue;
        }
        chars += text[byte..at].chars().count();
        byte = at;
        out.push((chars..chars + text[at..at + len].chars().count(), url));
    }
    out
}

/// `url` of [`nowhere`], as `target` links that file.
fn aimed(url: &str, target: &Target) -> Option<String> {
    if let Some(base) = &target.base {
        return Some(format!("{base}{url}"));
    }
    let (path, line) = match url.split_once("?line=") {
        Some((path, line)) => (path, line.split('#').next()?.parse().ok()),
        None => (url, None),
    };
    let path = links::decode(path.as_bytes())?;
    let home = path.strip_prefix(b"/").filter(|p| p.starts_with(b"~/"));
    target.url(home.unwrap_or(&path), line)
}

impl<'a> Files<'a> {
    fn session(&self) -> Option<&'a FleetSession> {
        super::data::session(self.app, self.session?)
    }

    /// The paths in `text`, as it stands there.
    pub fn text(&mut self, text: &str) -> Found {
        let (Some(s), Some(page)) = (self.session(), &self.app.lists.page) else {
            return Vec::new();
        };
        let key = (s.info.cwd.clone(), text.to_owned());
        let known = page.paths.borrow().found.get(&key).cloned();
        let paths = known.unwrap_or_else(|| {
            let paths = Arc::new(search(text, &s.info.cwd));
            let mut cache = page.paths.borrow_mut();
            if cache.found.len() >= KEPT {
                cache.found.clear();
            }
            cache.found.insert(key, paths.clone());
            paths
        });
        // No link server is started for a session that names nothing.
        if paths.is_empty() {
            return Vec::new();
        }
        let Some(target) = self.app.link_target(s) else {
            return Vec::new();
        };
        (paths.iter())
            .filter_map(|(at, url)| Some((at.clone(), self.mark_of(aimed(url, &target)?)?)))
            .collect()
    }

    /// The link that the name of `[name](to)` stands for, where only the name is shown; none for
    /// what names no file.
    pub fn address(&mut self, to: &str) -> Option<u32> {
        let s = self.session()?;
        links::address(to, &nowhere(&s.info.cwd))?;
        let target = self.app.link_target(s)?;
        self.mark_of(links::address(to, &target)?.0)
    }

    fn mark_of(&mut self, url: String) -> Option<u32> {
        let url = (url, self.session?.to_owned());
        let n = match self.urls.iter().position(|u| *u == url) {
            Some(n) => n,
            None => {
                self.urls.push(url);
                self.urls.len() - 1
            }
        };
        u32::try_from(n).ok().filter(|n| *n < NONE)
    }
}

/// What opens the file of `url`. A session on this machine may name a file that is on another: that
/// one is asked for through the fleet server, which looks for it there. Only the links in sight are
/// looked up, each once: some folders take long to say that a file is not in them.
pub fn opens(app: &App, (url, session): &Url) -> String {
    let (Some(path), Some(page)) = (url.strip_prefix("file://"), &app.lists.page) else {
        return url.clone();
    };
    if let Some(known) = page.paths.borrow().opens.get(url) {
        return known.clone();
    }
    let away = || {
        let path = links::decode(path.split(['?', '#']).next()?.as_bytes())?;
        let path = String::from_utf8(path).ok()?;
        if std::path::Path::new(&path).exists() {
            return None;
        }
        let s = super::data::session(app, session)?;
        let links = app.links.as_ref()?;
        let target = links.target(&s.machine, &s.info.session_id, &s.info.cwd)?;
        links::address(&path, &target).map(|(url, _)| url)
    };
    let opens = away().unwrap_or_else(|| url.clone());
    let mut cache = page.paths.borrow_mut();
    cache.opens.insert(url.clone(), opens.clone());
    opens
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

/// So many columns `span` has on the screen: letter by letter, and what can't be drawn left out.
fn drawn(span: &Span) -> usize {
    (span.styled_graphemes(Style::new()))
        .filter(|g| !g.symbol.contains(char::is_control))
        .map(|g| g.symbol.width())
        .sum()
}

/// The links of the marked characters in `lines`, which are drawn from the screen's top left, and
/// the lines without their marks.
pub fn take(app: &App, lines: &mut [Line<'static>], urls: &[Url], width: usize) -> Vec<Link> {
    let mut out = Vec::new();
    for (y, line) in lines.iter_mut().enumerate() {
        let mut x = 0;
        for s in &mut line.spans {
            let wide = drawn(s);
            let url = number(s.style.underline_color).and_then(|n| urls.get(n));
            if let Some(url) = url.filter(|_| x + wide <= width && wide > 0) {
                out.push(Link {
                    x: x as u16,
                    y: y as u16,
                    text: s.content.to_string(),
                    url: opens(app, url),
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
