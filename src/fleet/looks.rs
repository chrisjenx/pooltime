//! What there is to look at for a question: what its message or dialog links to, else what the
//! session linked to or made before it. Pictures, pages, notes and web links, all found by code:
//! never what a judge says is there. Never read here, only named; the session's agent looks
//! whether each opens ([`crate::fleet::claude::shown`]).

use pooltime_plugin::Shown;
use serde::{Deserialize, Serialize};

/// Links kept of one message.
pub const MAX_LOOKS: usize = 24;
const MAX_LABEL: usize = 80;
const MAX_TARGET: usize = 1000;
/// How far a bracket is looked for its end, so a line of open ones costs little.
const MAX_LINK: usize = 2000;
/// And of all brackets of a message together.
const MAX_SCAN: usize = 200_000;
const FILES: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".html", ".htm", ".md", ".pdf",
];

/// Other files a link may name.
const TEXTS: &[&str] = &[
    "txt", "log", "csv", "tsv", "json", "jsonl", "yaml", "yml", "toml", "xml", "rs", "go", "py",
    "rb", "js", "mjs", "ts", "tsx", "jsx", "java", "kt", "kts", "swift", "c", "h", "cpp", "sh",
    "sql", "css", "diff", "patch", "mp4", "mov", "webm", "mp3", "m4a", "wav",
];

/// One thing to look at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// What the message calls it, on one line; its file name or address where it has no words.
    pub label: String,
    /// An `https://` address, or a path on the session's machine (from `/` or `~/`).
    pub target: String,
    /// When the session wrote or made it, where that isn't in the question's own message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<u64>,
    /// `made` for a file only a tool wrote or sent; empty for one the session linked to.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// Why it does not open ([`Shown::wont`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wont: Option<String>,
}

impl Look {
    pub fn new(label: String, target: String) -> Look {
        Look {
            label,
            target,
            ..Look::default()
        }
    }

    fn of(s: &Shown) -> Look {
        Look {
            label: s.label.clone(),
            target: s.target.clone(),
            at: s.at,
            from: if is_made(s) { "made" } else { "" }.into(),
            wont: s.wont.clone(),
        }
    }
}

/// `s` as of the question's own message.
pub fn plain(s: &Shown) -> Look {
    Look {
        at: None,
        ..Look::of(s)
    }
}

/// Each target of `looks` once.
pub fn once(looks: &mut Vec<Look>) {
    let mut seen = std::collections::HashSet::new();
    looks.retain(|l| seen.insert(l.target.clone()));
}

fn is_made(s: &Shown) -> bool {
    matches!(s.from.as_str(), "made" | "sent")
}

/// The links of `text`, in order, each target once, at most [`MAX_LOOKS`]: markdown links and
/// pictures, and addresses and paths written out. Paths from the session's folder are put after
/// `cwd`. Code blocks are not read.
pub fn looks(text: &str, cwd: &str) -> Vec<Look> {
    let mut out: Vec<Look> = Vec::new();
    let mut code = false;
    let mut room = MAX_SCAN;
    for line in text.lines() {
        let start = line.trim_start();
        if start.starts_with("```") || start.starts_with("~~~") {
            code = !code;
        } else if !code {
            in_line(line, cwd, &mut room, &mut out);
        }
    }
    out.truncate(MAX_LOOKS);
    out
}

fn in_line(line: &str, cwd: &str, room: &mut usize, out: &mut Vec<Look>) {
    let mut add = |label: &str, raw: &str, named: bool| {
        let Some(target) = target(raw, cwd, named) else {
            return;
        };
        if out.iter().any(|l| l.target == target) {
            return;
        }
        let label = match tidy(label) {
            l if l.is_empty() => tidy(name_of(&target)),
            l if names_an_address(&l) => tidy(host_of(&target).unwrap_or(name_of(&target))),
            l => l,
        };
        out.push(Look::new(label, target));
    };
    let mut rest = line;
    let mut fresh = true;
    while let Some(c) = rest.chars().next() {
        if let Some((label, target, after)) = link(rest, room) {
            // A picture that is itself a link: both are there to open.
            let inside = label.strip_prefix('!').and_then(|l| link(l, room));
            let label = inside.map_or(label, |(alt, picture, _)| {
                add(alt, picture, true);
                alt
            });
            add(label, target, true);
            (rest, fresh) = (after, false);
            continue;
        }
        let bare = ["https://", "http://", "/", "~/"]
            .iter()
            .any(|p| rest.starts_with(p));
        if fresh && bare {
            let end = rest
                .find(|c: char| c.is_whitespace() || "()[]<>`'\"|,;*".contains(c))
                .unwrap_or(rest.len());
            add(
                "",
                rest[..end].trim_end_matches(['.', ':', '!', '?']),
                false,
            );
            rest = &rest[end..];
            // At least the first character was taken.
            fresh = false;
            continue;
        }
        fresh = c.is_whitespace() || "([<`'\"|*:".contains(c);
        rest = &rest[c.len_utf8()..];
    }
}

/// The markdown link `text` starts with: its label, its target, and what follows it.
fn link<'a>(text: &'a str, room: &mut usize) -> Option<(&'a str, &'a str, &'a str)> {
    let label_end = closing(text, '[', ']', room)?;
    let after = &text[label_end + 1..];
    let end = closing(after, '(', ')', room)?;
    let inner = after[1..end].trim();
    let target = match inner.strip_prefix('<').and_then(|t| t.split_once('>')) {
        Some((t, _)) => t,
        // A title may follow it.
        None => inner.split_once(" \"").map_or(inner, |(t, _)| t),
    };
    Some((&text[1..label_end], target.trim(), &after[end + 1..]))
}

/// Where the bracket `text` starts with is closed.
fn closing(text: &str, open: char, close: char, room: &mut usize) -> Option<usize> {
    if !text.starts_with(open) {
        return None;
    }
    let mut depth = 0;
    for (i, c) in text.char_indices().take_while(|(i, _)| *i < MAX_LINK) {
        *room = room.checked_sub(1)?;
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// `raw` as a [`Look::target`], when it is one the owner can open. `named`: it is a link's, so it
/// may be a path from `cwd`.
fn target(raw: &str, cwd: &str, named: bool) -> Option<String> {
    let odd = |c: char| c.is_control() || unseen(c);
    // A masked secret would not open.
    if raw.is_empty() || raw.len() > MAX_TARGET || raw.chars().any(odd) || raw.contains('•') {
        return None;
    }
    // A server of the session's own opens on its machine only: the view says so.
    let own = raw.strip_prefix("http://");
    let own = own.filter(|r| ["localhost", "127.0.0.1"].contains(&host_part(r)));
    if let Some(rest) = raw.strip_prefix("https://").or(own) {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        let fine = !host.is_empty() && !host.contains('@') && !raw.contains(char::is_whitespace);
        return fine.then(|| raw.to_owned());
    }
    // Another scheme (`mailto:`, `file:`), a drive, someone's home (`~name/`).
    let scheme = raw.split_once(':').is_some_and(|(s, _)| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    if scheme || raw.contains('\\') || (raw.starts_with('~') && !raw.starts_with("~/")) {
        return None;
    }
    let path = raw.split('#').next().unwrap_or_default();
    let path = without_line(&path.replace("%20", " ")).to_owned();
    if !(is_file(&path) || (named && is_text(&path)))
        || path.split('/').any(|p| p == "..")
        || path.starts_with("//")
    {
        return None;
    }
    if path.starts_with('/') || path.starts_with("~/") {
        return Some(from_home(&path, cwd));
    }
    let from_here = named && cwd.starts_with('/') && !path.contains("://");
    let path = path.strip_prefix("./").unwrap_or(&path);
    from_here.then(|| from_home(&format!("{}/{path}", cwd.trim_end_matches('/')), cwd))
}

/// Whether `path` is a file to look at, by its name.
pub fn is_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    FILES.iter().any(|e| lower.ends_with(e))
}

/// Text and code: only where a link names it, as messages are full of such names.
fn is_text(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && TEXTS.contains(&ext.to_ascii_lowercase().as_str())
    })
}

/// `path` without a `:12` or `:12:3` behind it.
fn without_line(path: &str) -> &str {
    let mut p = path;
    while let Some((before, n)) = p.rsplit_once(':') {
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        p = before;
    }
    p
}

/// The host of an address without its scheme and port.
fn host_part(rest: &str) -> &str {
    rest.split(['/', '?', '#', ':']).next().unwrap_or_default()
}

/// The home folder the session's folder `cwd` is in, with its last slash.
fn home_of(cwd: &str) -> Option<&str> {
    let deep = ["/Users/", "/home/", "/var/home/"]
        .into_iter()
        .find_map(|h| Some(h.len() + cwd.strip_prefix(h)?.find('/')? + 1));
    let root = cwd.starts_with("/root/").then_some("/root/".len());
    deep.or(root).map(|n| &cwd[..n])
}

/// `text` with the paths in the session's own home from `~/`, which its machine opens the same:
/// the home's name is not shown. One of another home stays as it is: it would open another file.
pub fn from_home(text: &str, cwd: &str) -> String {
    let cwd = format!("{}/", cwd.trim_end_matches('/'));
    let Some(home) = home_of(&cwd) else {
        return text.to_owned();
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(home) {
        out.push_str(&rest[..at]);
        // At the start of a path only.
        let inside = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~');
        out.push_str(if out.ends_with(inside) { home } else { "~/" });
        rest = &rest[at + home.len()..];
    }
    out.push_str(rest);
    out
}

/// Whether a label is, or names, an address: it could say another than the one it opens.
fn names_an_address(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.contains("://")
        || lower
            .split(|c: char| c.is_whitespace() || "()<>,;\"'/".contains(c))
            .any(|w| {
                let w = w.trim_matches('.');
                let Some((name, end)) = w.rsplit_once('.') else {
                    return false;
                };
                let ends = end.split([':', '?', '#']).next().unwrap_or_default();
                !name.is_empty()
                    && ends.len() >= 2
                    && ends.chars().all(char::is_alphabetic)
                    && !FILES.contains(&format!(".{ends}").as_str())
            })
}

/// A web address without its scheme.
fn web(target: &str) -> Option<&str> {
    (target.strip_prefix("https://")).or_else(|| target.strip_prefix("http://"))
}

fn host_of(target: &str) -> Option<&str> {
    let rest = web(target)?;
    rest.split(['/', '?', '#']).next()
}

fn name_of(target: &str) -> &str {
    match web(target) {
        Some(address) => address.trim_end_matches('/'),
        None => target.rsplit('/').next().unwrap_or(target),
    }
}

/// Characters that show nothing or turn the text around.
fn unseen(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// The session's words as a label: one line, no markdown marks, no home folder, cut.
fn tidy(label: &str) -> String {
    let plain: String = label
        .chars()
        .filter(|c| !unseen(*c) && !matches!(c, '*' | '`' | '[' | ']'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let line = super::guess::no_home_paths(&line);
    if line.chars().count() <= MAX_LABEL {
        return line;
    }
    let cut: String = line.chars().take(MAX_LABEL - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Most issues and pull requests listed of one question.
const MAX_NUMBERS: usize = 8;

/// An `#12` or `owner/repo#12` that `word` starts with after `before`: its repository (`repo`
/// where it names none), its number, and how long it is.
fn number<'a>(word: &'a str, repo: &'a str) -> Option<(&'a str, u64, usize)> {
    let at = word.find('#')?;
    let name = &word[..at];
    let part = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            && !p.starts_with('.')
    };
    let slug = |s: &str| s.split_once('/').is_some_and(|(o, r)| part(o) && part(r));
    let of = if name.is_empty() { repo } else { name };
    let digits = word[at + 1..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let end = at + 1 + digits;
    let whole = !word[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
    (slug(of) && (1..=6).contains(&digits) && whole)
        .then(|| Some((of, word[at + 1..end].parse().ok()?, end)))?
}

/// Where `#12` or `owner/repo#12` at the start of `word` leads on GitHub, and how long it is.
/// `repo`: the session's own, as `owner/repo`. An issue's address leads to a pull request too.
pub fn number_link(word: &str, repo: &str) -> Option<(String, usize)> {
    let (of, n, len) = number(word, repo)?;
    Some((format!("https://github.com/{of}/issues/{n}"), len))
}

/// The GitHub repository a session's `project` (`owner/repo[/folder]`) is in; empty for a folder.
pub fn repo_of(project: &str) -> &str {
    if project.starts_with(['~', '/', '.']) {
        return "";
    }
    let mut ends = project.match_indices('/').map(|(i, _)| i);
    match (ends.next(), ends.next()) {
        (Some(_), Some(second)) => &project[..second],
        (Some(_), None) => project,
        _ => "",
    }
}

/// The issues and pull requests `text` names by number, each once and none that `looks` has.
pub fn numbers(text: &str, repo: &str, looks: &mut Vec<Look>) {
    let key = |url: &str| {
        let rest = url.strip_prefix("https://github.com/")?;
        let mut p = rest.split(['/', '#', '?']);
        let (o, r, kind, n) = (p.next()?, p.next()?, p.next()?, p.next()?);
        ["issues", "pull"]
            .contains(&kind)
            .then(|| format!("{o}/{r}#{n}"))
    };
    let mut have: Vec<String> = looks.iter().filter_map(|l| key(&l.target)).collect();
    let edge = |c: char| c.is_whitespace() || "()[]<>{}`'\"|,;:*".contains(c);
    for word in text.split(edge) {
        let Some((of, n, _)) = number(word, repo) else {
            continue;
        };
        let id = format!("{of}#{n}");
        if have.len() >= MAX_NUMBERS || have.contains(&id) {
            continue;
        }
        let label = if of == repo {
            format!("#{n}")
        } else {
            id.clone()
        };
        let target = format!("https://github.com/{of}/issues/{n}");
        looks.push(Look::new(label, target));
        have.push(id);
    }
}

/// Whether one of `looks` may be the `what` a judge says to look at, and opens as far as anyone
/// looked.
pub fn shows(looks: &[Look], what: &str) -> bool {
    let wants = Wants::of(what);
    let named = |l: &Look| l.label.starts_with('#') && what.contains(&l.label);
    let open = looks.iter().filter(|l| l.wont.is_none());
    open.into_iter()
        .any(|l| named(l) || wants.fits(&l.label, &l.target))
}

/// What words ask the owner to look at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Wants {
    picture: bool,
    paper: bool,
    pull: bool,
}

const PICTURES: &[&str] = &[
    "picture",
    "drawing",
    "screenshot",
    "screen",
    "mock",
    "mockup",
    "image",
    "render",
    "preview",
    "sketch",
    "diagram",
    "photo",
    "layout",
    "look",
    "design",
    "prototype",
    "gallery",
    "sheet",
    "journey",
    "video",
    "page",
];
const PAPERS: &[&str] = &[
    "spec", "doc", "document", "plan", "report", "note", "writeup", "design", "table", "list",
    "pdf", "page", "summary",
];

/// The words of `text` in lower case, without the `s` of several.
fn words(text: &str) -> Vec<String> {
    let text = text.to_lowercase().replace("mock-up", "mockup");
    let text = text.replace("write-up", "writeup");
    let words = text.split(|c: char| !c.is_alphanumeric());
    words
        .filter(|w| !w.is_empty())
        .map(|w| match w.strip_suffix('s') {
            Some(one) if one.len() > 2 && !one.ends_with('s') => one.to_owned(),
            _ => w.to_owned(),
        })
        .collect()
}

impl Wants {
    fn of(text: &str) -> Wants {
        let words = words(text);
        let has = |of: &[&str]| words.iter().any(|w| of.contains(&w.as_str()));
        Wants {
            picture: has(PICTURES),
            paper: has(PAPERS),
            pull: has(&["pr", "pull"]),
        }
    }

    fn nothing(self) -> bool {
        self == Wants::default()
    }

    /// Whether `target`, called `label`, may be what is meant.
    fn fits(self, label: &str, target: &str) -> bool {
        if self.nothing() {
            return true;
        }
        let low = target.to_ascii_lowercase();
        let ends = |of: &[&str]| of.iter().any(|e| low.ends_with(e));
        if let Some(address) = web(&low) {
            let pull = address.contains("/pull/");
            // Its label says what a web page is; a server of the session's own shows what it made.
            let named = Wants::of(label);
            return (self.pull && pull)
                || (self.picture && (named.picture || low.starts_with("http://")))
                || (self.paper && (named.paper || address.contains("/blob/")));
        }
        let page = ends(&[".html", ".htm", ".pdf"]);
        (self.picture && (page || (is_file(target) && !ends(&[".md"]))))
            || (self.paper && (page || ends(&[".md", ".txt", ".csv"])))
    }
}

/// How far before a question what is linked to or made is taken for what it means.
const LINKED_BEFORE: u64 = 24 * 3600 * 1000;
const MADE_BEFORE: u64 = 2 * 3600 * 1000;
/// Links this long before it are surely what it speaks of.
const NEAR: u64 = 3600 * 1000;
/// And how many messages with something to open back.
const MESSAGES_BACK: usize = 12;
/// What a tool made just before stands for a set only when made together.
const MADE_TOGETHER: u64 = 20 * 60 * 1000;
const MAX_MADE: usize = 8;

/// What a question means the owner to look at.
#[derive(Clone, Copy, Debug)]
pub struct Meant<'a> {
    pub what: &'a str,
    /// All the question says.
    pub question: &'a str,
    /// A judge says so; else only its words read as if ([`speaks_of`]).
    pub judged: bool,
}

/// The question's own `asking` looks with what its agent found of them in `shown`, and where
/// something is `meant` and none of them is that, what
/// came before it: linked to in a message, else made. `at`: when the question was put.
pub fn find(
    asking: Vec<Look>,
    shown: &[Shown],
    at: Option<u64>,
    meant: Option<Meant>,
) -> Vec<Look> {
    let mut own = asking;
    for l in &mut own {
        let seen = shown.iter().rfind(|s| s.target == l.target);
        l.wont = seen.and_then(|s| s.wont.clone());
    }
    let Some(meant) = meant else {
        own.truncate(MAX_LOOKS);
        return own;
    };
    let wants = Wants::of(meant.what);
    let opens = |l: &Look| l.wont.is_none() && wants.fits(&l.label, &l.target);
    if own.iter().any(opens) {
        own.truncate(MAX_LOOKS);
        return own;
    }
    let before = |s: &&Shown, most: u64| match (s.at, at) {
        (Some(s), Some(at)) => s <= at && at - s <= most,
        _ => true,
    };
    let fits = |s: &&Shown| wants.fits(&s.label, &s.target);
    let linked = |s: &&Shown| !is_made(s) && before(s, LINKED_BEFORE) && fits(s);
    let linked: Vec<&Shown> = shown.iter().filter(linked).collect();
    // The message nearest to the question whose links are called what it calls them.
    let mut messages: Vec<Vec<&Shown>> = Vec::new();
    for s in linked.iter().rev() {
        let full = messages.len() == MESSAGES_BACK;
        match messages.last_mut() {
            Some(m) if m[0].at == s.at => m.insert(0, s),
            _ if full => break,
            _ => messages.push(vec![s]),
        }
    }
    let named = distinct(&format!("{} {}", meant.what, meant.question));
    let score = |m: &[&Shown]| {
        let of: String = m
            .iter()
            .map(|s| format!("{} {} ", s.label, name_of(&s.target)))
            .collect();
        let of = distinct(&of);
        named.iter().filter(|w| of.contains(w)).count()
    };
    let near = |m: &[&Shown]| match (m[0].at, at) {
        (Some(s), Some(at)) => at.saturating_sub(s) <= NEAR,
        _ => true,
    };
    // Links from long before count only when they are called what a judge says is to be seen: any
    // others would show the owner the wrong thing.
    let may = |m: &[&Shown]| near(m) || (meant.judged && score(m) > 1);
    let alive = |m: &[&Shown]| m.iter().any(|s| s.wont.is_none());
    let alive: Vec<&Vec<&Shown>> = messages.iter().filter(|m| alive(m) && may(m)).collect();
    // The nearest that is called so at all, else the nearest.
    let best = (alive.iter().find(|m| score(m) > 0)).or(alive.first());
    // A note is written for many a reason: only one the question names.
    let tools = made(shown, |s| {
        let picture = wants.picture && !s.target.to_ascii_lowercase().ends_with(".md");
        is_made(s) && before(s, MADE_BEFORE) && fits(s) && (picture || score(&[s]) > 0)
    });
    let mut found: Vec<Look> = match best {
        Some(m) => m.iter().map(|s| Look::of(s)).collect(),
        None => tools,
    };
    if found.is_empty() && own.is_empty() {
        // Nothing opens: what it meant, as gone.
        let last = messages.first().filter(|m| may(m)).into_iter().flatten();
        found = last.map(|s| Look::of(s)).collect();
    }
    found.retain(|f| !own.iter().any(|o| o.target == f.target));
    found.extend(own);
    found.truncate(MAX_LOOKS);
    found
}

/// The files tools wrote last, together, that are still there.
fn made(shown: &[Shown], wanted: impl Fn(&&Shown) -> bool) -> Vec<Look> {
    let files: Vec<&Shown> = shown
        .iter()
        .filter(|s| wanted(s) && s.wont.is_none())
        .collect();
    let Some(last) = files.last().and_then(|s| s.at) else {
        return Vec::new();
    };
    let together = |s: &&&Shown| {
        s.at.is_some_and(|at| last.saturating_sub(at) <= MADE_TOGETHER)
    };
    let set: Vec<&Shown> = files.iter().filter(together).copied().collect();
    let from = set.len().saturating_sub(MAX_MADE);
    set[from..].iter().map(|s| Look::of(s)).collect()
}

/// Words any two messages share.
const COMMON: &[&str] = &[
    "with", "from", "this", "that", "your", "when", "what", "which", "once", "same", "after",
    "before", "first", "question", "answer", "answered", "session", "small", "https", "http",
    "the", "and", "for", "are", "you", "was", "not", "all", "new", "old", "see", "one", "two",
    "can", "may", "its", "has", "but", "any", "how", "why", "png", "jpg", "html", "should",
];

/// The words that tell one thing from another.
fn distinct(text: &str) -> Vec<String> {
    let mut w = words(text);
    let plain = |w: &String| {
        w.chars().count() > 2
            && !PICTURES.contains(&w.as_str())
            && !PAPERS.contains(&w.as_str())
            && !COMMON.contains(&w.as_str())
    };
    w.retain(plain);
    w.sort();
    w.dedup();
    w
}

/// What `question` speaks of as shown already ("the seven drawings", "pictures 1 to 5"), in its
/// words; none where it only offers to make some.
pub fn speaks_of(question: &str) -> Option<String> {
    const POINTS: &[&str] = &[
        "the", "these", "those", "this", "both", "two", "three", "four", "five", "six", "seven",
        "eight", "nine", "new", "redone", "my", "attached", "linked", "a", "an",
    ];
    const OFFERS: &[&str] = &[
        "make", "draw", "take", "create", "produce", "write", "capture",
    ];
    let sentences = question.split_inclusive(['.', '?', '!', '\n', ';']);
    sentences
        .filter(|s| {
            let words = words(s);
            words.iter().enumerate().any(|(n, w)| {
                let shown = |w: &str| {
                    !["look", "list", "table", "page", "screen", "summary", "note"].contains(&w)
                        && (PICTURES.contains(&w) || PAPERS.contains(&w))
                };
                let from = n.saturating_sub(5);
                let before = &words[from..n];
                let has = |of: &[&str]| before.iter().any(|w| of.contains(&w.as_str()));
                let counted = words.get(n + 1).is_some_and(|w| w.parse::<u8>().is_ok());
                shown(w) && (counted || (has(POINTS) && !has(OFFERS)))
            })
        })
        .map(str::trim)
        .next()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(String, String)> {
        looks(text, "/w/app")
            .into_iter()
            .map(|l| (l.label, l.target))
            .collect()
    }

    #[test]
    fn a_messages_links_are_listed_in_order_with_their_labels() {
        let text = "Three screens:\n\
                    - [Voice search while you drive](/w/app/.scratch/voice.png)\n\
                    - ![**Empty** cart](.scratch/cart (1).webp \"Cart\")\n\
                    - [Notes](./docs/shop.md#sizes), see https://example.com/a?b=1.\n\
                    Also `/w/app/report.pdf`, ~/x/page.html and [again](/w/app/report.pdf).";
        let want = [
            ("Voice search while you drive", "/w/app/.scratch/voice.png"),
            ("Empty cart", "/w/app/.scratch/cart (1).webp"),
            ("Notes", "/w/app/docs/shop.md"),
            ("example.com/a?b=1", "https://example.com/a?b=1"),
            ("report.pdf", "/w/app/report.pdf"),
            ("page.html", "~/x/page.html"),
        ];
        let got = found(text);
        let got: Vec<(&str, &str)> = got.iter().map(|(l, t)| (&**l, &**t)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn what_the_owner_cannot_open_is_no_look() {
        for text in [
            "[code](src/main) and /usr/bin/env, and/or a/b.png",
            "http://192.0.2.1:3000/a.png",
            "[x](javascript:alert.md())",
            "[x](https://me:pw@example.com/)",
            "[x](https://example.com/?key=•••)",
            "[x](../../other/a.png)",
            "[x](ftp://example.com/a.png)",
            "```\nhttps://example.com\n```",
            "[x] (/w/a.png",
            "[",
            "",
        ] {
            let got = found(text);
            // The last but two is a path written out after an open bracket.
            let want = usize::from(text.starts_with("[x] ("));
            assert_eq!(got.len(), want, "{text}: {got:?}");
        }
        assert!(
            looks("[x](a.png)", "").is_empty(),
            "no folder to put it after"
        );
    }

    #[test]
    fn other_schemes_and_other_homes_are_no_looks() {
        for text in [
            "[x](mailto:a@example.com.md)",
            "[x](data:image/a.png)",
            "[x](file:///w/a.png)",
            "file:///w/a.png",
            "[x](C:\\a.png)",
            "[x](~ann/a.png)",
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_label_never_names_another_address_than_the_one_it_opens() {
        for (label, want) in [
            ("https://bank.example.org/pay", "example.com"),
            ("bank.example.org", "example.com"),
            ("Pay at bank.example.org now", "example.com"),
            ("The cart page", "The cart page"),
            ("cart.html", "cart.html"),
        ] {
            let got = found(&format!("[{label}](https://example.com/a)"));
            assert_eq!(got[0].0, want, "{label}");
        }
    }

    #[test]
    fn a_picture_that_is_a_link_is_both() {
        let got = found("[![The cart](cart.png)](https://example.com/cart)");
        let want = [
            ("The cart", "/w/app/cart.png"),
            ("The cart", "https://example.com/cart"),
        ];
        assert_eq!(got, want.map(|(l, t)| (l.to_owned(), t.to_owned())));
    }

    #[test]
    fn the_home_of_the_session_is_not_named() {
        let of = |text: &str| looks(text, "/Users/me/shop")[0].target.clone();
        assert_eq!(of("[x](a.png)"), "~/shop/a.png");
        assert_eq!(of("/Users/me/b.png"), "~/b.png");
        // Another's would open another file from `~/`.
        assert_eq!(of("/Users/user/b.png"), "/Users/user/b.png");
        let text = "See `/Users/me/a` and /w/Users/me/b.";
        assert_eq!(from_home(text, "/Users/me"), "See `~/a` and /w/Users/me/b.");
    }

    #[test]
    fn open_brackets_cost_little() {
        let start = std::time::Instant::now();
        assert_eq!(found(&"[".repeat(200_000)), []);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn labels_are_tidied_and_the_list_is_short() {
        let long = "word ".repeat(40);
        let text = format!("[a\u{7}b\u{202e}c\t d](/a.png) [{long}](/b.png)");
        let got = found(&text);
        assert_eq!(got[0].0, "a bc d");
        assert!(got[1].0.chars().count() <= MAX_LABEL && got[1].0.ends_with('…'));
        let many: String = (0..40).map(|n| format!("[n{n}](/{n}.png) ")).collect();
        assert_eq!(found(&many).len(), MAX_LOOKS);
        assert_eq!(found(&many)[7].0, "n7");
        assert!(!found("[/Users/me/a.png](/Users/me/a.png)")[0]
            .0
            .contains("/Users"));
    }

    fn shown(label: &str, target: &str, at: u64, from: &str) -> Shown {
        Shown {
            label: label.into(),
            target: target.into(),
            at: Some(at),
            from: from.into(),
            wont: None,
        }
    }

    const MIN: u64 = 60_000;

    fn targets(l: &[Look]) -> Vec<&str> {
        l.iter().map(|l| l.target.as_str()).collect()
    }

    fn judged<'a>(what: &'a str, question: &'a str) -> Option<Meant<'a>> {
        Some(Meant {
            what,
            question,
            judged: true,
        })
    }

    #[test]
    fn what_is_meant_is_found_in_an_earlier_message() {
        let all = [
            shown("The old map", "/w/map.png", 10 * MIN, "message"),
            shown("The cart", "/w/cart.png", 50 * MIN, "message"),
            shown("The list", "/w/list.png", 50 * MIN, "message"),
            shown("notes.md", "/w/notes.md", 55 * MIN, "message"),
            shown("later.png", "/w/later.png", 70 * MIN, "message"),
        ];
        let at = Some(60 * MIN);
        let own = looks("See [the log](/w/log.md).", "/w");
        let got = find(
            own.clone(),
            &all,
            at,
            judged("the drawings", "Are they good?"),
        );
        assert_eq!(targets(&got), ["/w/cart.png", "/w/list.png", "/w/log.md"]);
        assert_eq!(got[0].at, Some(50 * MIN));
        // The one it names, though another is nearer.
        let got = find(vec![], &all, at, judged("the map drawing", "Is it good?"));
        assert_eq!(targets(&got), ["/w/map.png"]);
        // Its own message has it, or nothing is meant: nothing else is looked for.
        let mine = looks("[cart](/w/new.png)", "/w");
        assert_eq!(
            find(mine.clone(), &all, at, judged("the drawing", "")),
            mine
        );
        assert_eq!(find(own.clone(), &all, at, None), own);
    }

    #[test]
    fn what_a_tool_made_stands_where_nothing_was_linked_to() {
        let all = [
            shown("old.png", "/w/old.png", MIN, "made"),
            shown("a.png", "/w/a.png", 50 * MIN, "made"),
            shown("b.png", "/w/b.png", 55 * MIN, "sent"),
            shown("plan.md", "/w/plan.md", 56 * MIN, "made"),
        ];
        let got = find(vec![], &all, Some(60 * MIN), judged("the pictures", ""));
        assert_eq!(targets(&got), ["/w/a.png", "/w/b.png"]);
        assert_eq!(got[0].from, "made");
        // Long ago is not just before.
        let got = find(vec![], &all, Some(900 * MIN), judged("the pictures", ""));
        assert_eq!(got, []);
    }

    #[test]
    fn what_is_gone_gives_way_and_is_shown_as_gone_when_nothing_is_left() {
        let mut gone = shown("The cart", "/w/cart.png", 50 * MIN, "message");
        gone.wont = Some("gone".into());
        let mine = || looks("[cart](/w/cart.png)", "/w");
        let at = Some(60 * MIN);
        let got = find(
            mine(),
            std::slice::from_ref(&gone),
            at,
            judged("the drawing", ""),
        );
        assert_eq!(got[0].wont.as_deref(), Some("gone"));
        let got = find(
            vec![],
            std::slice::from_ref(&gone),
            at,
            judged("the drawing", ""),
        );
        assert_eq!(got[0].wont.as_deref(), Some("gone"));
        let all = [gone, shown("New", "/w/new.png", 40 * MIN, "message")];
        let got = find(mine(), &all, at, judged("the drawing", ""));
        assert_eq!(targets(&got), ["/w/new.png", "/w/cart.png"]);
    }

    #[test]
    fn a_question_says_when_it_speaks_of_something_shown() {
        for (text, is) in [
            ("Should I build it as in the seven drawings?", true),
            ("Are pictures 1 to 5 good?", true),
            ("Do you approve the design doc as it stands?", true),
            ("Should I make the mocks now?", false),
            ("May I merge it?", false),
            ("Which colour should the badge have?", false),
        ] {
            assert_eq!(speaks_of(text).is_some(), is, "{text}");
        }
    }

    #[test]
    fn numbers_lead_to_their_issue() {
        let mut l = looks("[the PR](https://github.com/o/shop/pull/88)", "/w");
        let text = "Did #163 land, (o/other#7), PR #88 and #163? Not a#1, #12ab, /x/y#3 or ##.";
        numbers(text, "o/shop", &mut l);
        let got: Vec<_> = l.iter().map(|l| (&*l.label, &*l.target)).collect();
        assert_eq!(
            got[1..],
            [
                ("#163", "https://github.com/o/shop/issues/163"),
                ("o/other#7", "https://github.com/o/other/issues/7"),
            ]
        );
        // No repository of its own.
        let mut l = vec![];
        numbers("#163", repo_of("~/notes"), &mut l);
        assert_eq!(l, []);
        assert_eq!(repo_of("o/shop/web/app"), "o/shop");
        assert_eq!(repo_of("shop"), "");
    }

    #[test]
    fn what_a_judge_names_is_shown_or_not() {
        let l = looks("[log](https://example.com/log) [cart](/w/cart.png)", "/w");
        assert!(shows(&l, "the drawing of the cart"));
        assert!(!shows(&l[..1], "the drawing of the cart"));
        let mut gone = l.clone();
        gone[1].wont = Some("gone".into());
        assert!(!shows(&gone, "the drawing"));
    }

    #[test]
    fn a_link_may_name_any_text_and_a_line() {
        let got = found("[code](src/main.rs:12) [dev](http://localhost:3000/a) src/other.rs");
        let want = [
            ("code", "/w/app/src/main.rs"),
            ("dev", "http://localhost:3000/a"),
        ];
        assert_eq!(got, want.map(|(l, t)| (l.to_owned(), t.to_owned())));
    }
}
