//! What there is to look at for a question: what its message or dialog links to, else what the
//! session linked to or made before it. Pictures, pages, notes and web links, all found by code:
//! never what a judge says is there. Never read here, only named; the session's agent looks
//! whether each opens ([`crate::fleet::claude::shown`]).

use std::net::Ipv4Addr;

use pooltime_plugin::Shown;
use serde::{Deserialize, Serialize};
use url::{Host, Url};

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
    /// `made` for a file only a tool wrote or sent; for an issue whose address the session never gave
    /// `built` ([`BUILT`]), [`TRACKER_ISSUE`] or [`TRACKER_OWNER`]; empty for what it linked to.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// Why it does not open ([`Shown::wont`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wont: Option<String>,
    /// Nobody looked whether it is there: opening it may make its machine ask someone there first
    /// ([`Shown::unchecked`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unchecked: bool,
    /// It may be what the question means, no more: only its kind fits, or it is from long before.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub maybe: bool,
}

impl Look {
    /// Whether it may be the `what` a judge says to look at. An issue or a pull request only
    /// where that names it, or one of its sort.
    pub fn may_be(&self, what: &str) -> bool {
        if self.named_in(what) {
            return true;
        }
        if let Some(n) = Numbered::at(&self.target) {
            let said = words(what);
            let sort = if self.target.contains("/pull/") {
                &["pr", "pull"][..]
            } else {
                &["issue", "pr", "pull"][..]
            };
            return said
                .iter()
                .any(|w| sort.contains(&w.as_str()) || *w == n.n.to_string());
        }
        Wants::of(what).fits(&self.label, &self.target)
    }

    /// Whether `what` has its file name, its address or its id: a name no other thing has by chance.
    fn named_in(&self, what: &str) -> bool {
        let what = what.to_lowercase();
        [self.label.as_str(), name_of(&self.target), &self.target]
            .iter()
            .map(|n| n.to_lowercase())
            .filter(|n| n.len() > 3 && !n.contains(' ') && n.contains(['.', '-', '/']))
            .any(|n| {
                what.match_indices(&n).any(|(at, _)| {
                    let word = char::is_alphanumeric;
                    !what[..at].ends_with(word) && !what[at + n.len()..].starts_with(word)
                })
            })
    }

    /// An issue of a tracker that nothing gives the address of: only named.
    fn unaddressed(id: String) -> Look {
        Look {
            wont: Some(NO_ADDRESS.into()),
            ..Look::new(id.clone(), id)
        }
    }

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
            unchecked: s.unchecked,
            maybe: false,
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
    links_of(text, |raw, named| target(raw, cwd, named))
}

/// The web pages that `text` links to, as [`looks`] lists them, also those without encryption: they
/// may say something. A server of the session's own is none.
pub fn pages(text: &str) -> Vec<Look> {
    links_of(text, |raw, _| {
        let fine = sound(raw) && web(raw).is_some_and(|rest| address(raw, rest));
        (fine && !is_own_server(raw))
            .then(|| ascii_host(raw))
            .flatten()
    })
}

/// Whether `target` is a server that the session runs, which opens on its machine only: one at any
/// name or address of the machine itself, however a browser may be told it (`127.1`, `0x7f000001`).
pub fn is_own_server(target: &str) -> bool {
    let own = |ip: Ipv4Addr| ip.is_loopback() || ip.is_unspecified();
    let url = web(target).and_then(|_| Url::parse(target).ok());
    match url.as_ref().and_then(Url::host) {
        Some(Host::Ipv4(ip)) => own(ip),
        Some(Host::Ipv6(ip)) => {
            ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(own)
        }
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.');
            d == "localhost" || d.ends_with(".localhost")
        }
        None => false,
    }
}

/// The web address `raw` with its host in the letters it is looked up by (`xn--…`): one of another
/// alphabet may look like a host the owner knows. `None` where no browser opens it.
fn ascii_host(raw: &str) -> Option<String> {
    let host = web(raw).map(host_part).unwrap_or_default();
    if host.is_ascii() {
        return Some(raw.to_owned());
    }
    let url = Url::parse(raw).ok()?;
    Some(raw.replacen(host, url.host_str()?, 1))
}

/// The web address `raw` as it is opened and shown ([`ascii_host`]).
pub fn as_opened(raw: &str) -> String {
    ascii_host(raw).unwrap_or_else(|| raw.to_owned())
}

/// The links of `text` that `to` has a target for, which gets what each says and whether a link
/// names it.
fn links_of(text: &str, to: impl Fn(&str, bool) -> Option<String>) -> Vec<Look> {
    let mut out: Vec<Look> = Vec::new();
    let mut code = false;
    let mut room = MAX_SCAN;
    for line in text.lines() {
        let start = line.trim_start();
        if start.starts_with("```") || start.starts_with("~~~") {
            code = !code;
        } else if !code {
            in_line(line, &to, &mut room, &mut out);
        }
    }
    out.truncate(MAX_LOOKS);
    out
}

fn in_line(
    line: &str,
    to: &impl Fn(&str, bool) -> Option<String>,
    room: &mut usize,
    out: &mut Vec<Look>,
) {
    let mut add = |label: &str, raw: &str, named: bool| {
        let Some(target) = to(raw, named) else {
            return;
        };
        if out.iter().any(|l| l.target == target) {
            return;
        }
        let label = match tidy(label) {
            l if l.is_empty() => tidy(name_of(&target)),
            l if names_an_address(&l) => tidy(host_of(&target).unwrap_or(name_of(&target))),
            // It reads as a file, and opens a web page.
            l if is_file(&l) || is_text(&l) => match host_of(&target) {
                Some(host) => tidy(&format!("{l} ({host})")),
                None => l,
            },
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
            // An address like `[::1]` has brackets of its own.
            let host = web(rest).filter(|h| h.starts_with('['));
            let from = host.map_or(0, |h| rest.len() - h.len() + host_part(h).len());
            let end = rest[from..]
                .find(|c: char| c.is_whitespace() || "()[]<>`'\"|,;*".contains(c))
                .map_or(rest.len(), |end| from + end);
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

/// Whether an address may be `raw` at all.
fn sound(raw: &str) -> bool {
    let odd = |c: char| c.is_control() || unseen(c);
    // A masked secret would not open.
    !raw.is_empty() && raw.len() <= MAX_TARGET && !raw.chars().any(odd) && !raw.contains('•')
}

/// Whether the web address `raw`, `rest` without its scheme, names a host and no sign-in.
fn address(raw: &str, rest: &str) -> bool {
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty() && !host.contains('@') && !raw.contains(char::is_whitespace)
}

/// `raw` as a [`Look::target`], when it is one the owner can open. `named`: it is a link's, so it
/// may be a path from `cwd`.
fn target(raw: &str, cwd: &str, named: bool) -> Option<String> {
    if !sound(raw) {
        return None;
    }
    // A server of the session's own opens on its machine only: the view says so.
    let own = raw.strip_prefix("http://").filter(|_| is_own_server(raw));
    if let Some(rest) = raw.strip_prefix("https://").or(own) {
        return address(raw, rest).then(|| ascii_host(raw)).flatten();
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
    if let Some(end) = rest.find(']').filter(|_| rest.starts_with('[')) {
        return &rest[..=end];
    }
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

/// An issue or pull request that a text names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Numbered {
    /// Its repository, `owner/repo`.
    pub of: String,
    pub n: u64,
}

impl Numbered {
    /// `#12` in the session's own `repo`, else `owner/repo#12`.
    pub fn label(&self, repo: &str) -> String {
        if self.of.eq_ignore_ascii_case(repo) {
            format!("#{}", self.n)
        } else {
            format!("{}#{}", self.of, self.n)
        }
    }

    /// An issue's address leads to a pull request too.
    pub fn url(&self) -> String {
        format!("https://github.com/{}/issues/{}", self.of, self.n)
    }

    /// The one that `url` leads to.
    pub fn at(url: &str) -> Option<Numbered> {
        let mut p = url
            .strip_prefix("https://github.com/")?
            .split(['/', '#', '?']);
        let (o, r, kind, n) = (p.next()?, p.next()?, p.next()?, p.next()?);
        ["issues", "pull"].contains(&kind).then_some(())?;
        let of = format!("{o}/{r}");
        Some(Numbered {
            of,
            n: n.parse().ok()?,
        })
    }
}

/// The `#12` or `owner/repo#12` that `word` starts with, and how long that is.
pub fn number_at(word: &str, repo: &str) -> Option<(Numbered, usize)> {
    let (of, n, len) = number(word, repo)?;
    let of = of.to_owned();
    Some((Numbered { of, n }, len))
}

/// Words that may stand before `#12`, or before "PR #12", and name no other project. After any
/// other word it is taken for that one's ("infra #36", "option #2").
const PLAIN_BEFORE: &[&str] = &[
    "a",
    "about",
    "after",
    "against",
    "also",
    "an",
    "and",
    "approve",
    "are",
    "as",
    "at",
    "because",
    "before",
    "behind",
    "block",
    "blocked",
    "blocks",
    "both",
    "build",
    "but",
    "by",
    "can",
    "check",
    "close",
    "closed",
    "closes",
    "closing",
    "did",
    "does",
    "draft",
    "every",
    "existing",
    "file",
    "filed",
    "fix",
    "fixed",
    "fixes",
    "follow-up",
    "for",
    "from",
    "github",
    "has",
    "how",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "land",
    "landed",
    "lands",
    "last",
    "linked",
    "merge",
    "merged",
    "merges",
    "merging",
    "my",
    "new",
    "next",
    "not",
    "now",
    "of",
    "old",
    "on",
    "once",
    "only",
    "open",
    "opened",
    "or",
    "our",
    "over",
    "per",
    "publish",
    "push",
    "rebase",
    "related",
    "release",
    "reopen",
    "revert",
    "review",
    "reviewed",
    "same",
    "see",
    "separate",
    "ship",
    "since",
    "so",
    "than",
    "that",
    "the",
    "their",
    "then",
    "these",
    "this",
    "those",
    "to",
    "tracking",
    "under",
    "until",
    "update",
    "updated",
    "via",
    "vs",
    "waits",
    "was",
    "when",
    "whether",
    "while",
    "with",
    "without",
    "yes",
    "your",
];
/// Words that say what `#12` is.
const NUMBERED: &[&str] = &["issue", "issues", "pr", "prs"];

/// Words that may stand before "repo", or after "in" or "on", and name no project.
const NO_PROJECT: &[&str] = &[
    "a",
    "all",
    "an",
    "both",
    "case",
    "ci",
    "detail",
    "draft",
    "each",
    "full",
    "general",
    "git",
    "github",
    "google",
    "hold",
    "it",
    "its",
    "last",
    "line",
    "main",
    "master",
    "my",
    "order",
    "our",
    "own",
    "parallel",
    "particular",
    "place",
    "practice",
    "private",
    "prod",
    "production",
    "progress",
    "public",
    "review",
    "same",
    "short",
    "staging",
    "sync",
    "that",
    "the",
    "their",
    "them",
    "these",
    "this",
    "those",
    "time",
    "today",
    "top",
    "track",
    "turn",
    "which",
    "whole",
    "yesterday",
    "your",
];
const REPO: &[&str] = &[
    "repo",
    "repo's",
    "repos",
    "repository",
    "repository's",
    "project",
    "project's",
];
const IN: &[&str] = &["in", "on", "from", "of", "at", "for", "to"];

/// `word` in lower case without what stands around it.
fn bare_word(word: &str) -> String {
    let edge = |c: char| !(c.is_alphanumeric() || c == '_');
    word.trim_matches(edge).to_lowercase()
}

/// Whether `word` may be the name of another project than `repo`.
fn other_project(word: &str, repo: &str) -> bool {
    let own = repo.rsplit('/').next().unwrap_or_default();
    let name = word.starts_with(|c: char| c.is_alphabetic());
    let mine = word.eq_ignore_ascii_case(own) || word.eq_ignore_ascii_case(repo);
    name && !mine && !NO_PROJECT.contains(&word)
}

/// Whether `word` is another repository of the same owner's (`o/infra`).
fn beside(word: &str, repo: &str) -> bool {
    let owner = repo.split('/').next().unwrap_or_default();
    let of = word.split_once('/').filter(|(o, r)| {
        !owner.is_empty() && o.eq_ignore_ascii_case(owner) && !r.is_empty() && !r.contains('/')
    });
    of.is_some() && !word.eq_ignore_ascii_case(repo)
}

/// Whether the `words` of a sentence so far say that what comes is another project's: "In infra I
/// opened", "The infra repo has", "On o/infra".
fn led_elsewhere(words: &[String], repo: &str) -> bool {
    let w = |back: usize| {
        words
            .len()
            .checked_sub(back)
            .map_or("", |n| words[n].as_str())
    };
    const WHO: &[&str] = &[
        "i", "i've", "we", "we've", "you", "there", "they", "it", "she", "he",
    ];
    (REPO.contains(&w(1)) && other_project(w(2), repo))
        || beside(w(1), repo)
        || (words.len() == 3
            && IN.contains(&w(3))
            && other_project(w(2), repo)
            && WHO.contains(&w(1)))
}

/// Whether what follows a number in its sentence says the same: "in infra", "on o/infra", "in the
/// infra repo".
fn told_elsewhere(after: &str, repo: &str) -> bool {
    let mut words: Vec<String> = Vec::new();
    for w in after.split_whitespace().take(12) {
        words.push(bare_word(w));
        if w.ends_with(['.', ',', ';', ':', '!', '?', ')']) {
            break;
        }
    }
    let at = |n: usize| words.get(n).map_or("", String::as_str);
    let next = IN.contains(&at(0)) && other_project(at(1), repo);
    let mut two = words.windows(2);
    next || two.any(|w| REPO.contains(&w[1].as_str()) && other_project(&w[0], repo))
        || words.iter().any(|w| beside(w, repo))
}

/// The issues and pull requests that `text` names, each once. A bare `#12` is `repo`'s only where
/// the text says that it is an issue or a pull request and names no other project beside it, or
/// where it is among the `known` numbers of that repository; with one doubtful mention of a number
/// none of its bare ones counts. `linked`: also those that a link or an address leads to.
pub fn numbered(text: &str, repo: &str, known: &[u64], linked: bool) -> Vec<Numbered> {
    let mut out: Vec<Numbered> = Vec::new();
    let mut doubt: Vec<u64> = Vec::new();
    let own_name = repo.rsplit('/').next().unwrap_or_default().to_lowercase();
    let own = |of: &str| !repo.is_empty() && of.eq_ignore_ascii_case(repo);
    let mut room = MAX_SCAN;
    for line in text.lines() {
        // The words before this one in its sentence; none where a bracket or a stop is between.
        let mut before: Vec<String> = Vec::new();
        // The number just before: whose it is taken for.
        let mut last: Option<bool> = None;
        // Another repository was named in this sentence.
        let mut abroad = false;
        let mut sentence: Vec<String> = Vec::new();
        let mut rest = line.trim_start();
        while !rest.is_empty() {
            if let Some((label, target, after)) = link(rest, &mut room) {
                let to = Numbered::at(target);
                let away = to.as_ref().is_none_or(|t| !own(&t.of));
                abroad |= away && to.is_some();
                if away {
                    // The same number further on is the linked one's.
                    let named = label
                        .split(['#', ' ', '(', ')'])
                        .filter_map(|w| w.parse::<u64>().ok());
                    doubt.extend(named.filter(|_| label.contains('#')));
                }
                if linked {
                    out.extend(to);
                }
                rest = after.trim_start();
                before = vec!["(link)".into()];
                last = None;
                continue;
            }
            // A link may start inside a word.
            let ends = |(_, c): &(usize, char)| c.is_whitespace() || *c == '[';
            let end = rest.char_indices().skip(1).find(ends);
            let (word, after) = rest.split_at(end.map_or(rest.len(), |(at, _)| at));
            rest = after.trim_start();
            if word.starts_with("https://") {
                let to = Numbered::at(word.trim_end_matches(['.', ',', ')', ':', ';']));
                abroad |= to.as_ref().is_some_and(|t| !own(&t.of));
                out.extend(to.filter(|_| linked));
                before = vec!["(link)".into()];
                if word.ends_with([',', ';', '.', ')']) {
                    before.clear();
                }
                last = None;
                continue;
            }
            let edge = |c: char| "()[]<>{}`'\"|,;:*".contains(c);
            for part in word.split_inclusive(edge) {
                let stop = part.ends_with(|c: char| "([<{|,;".contains(c));
                let part = part.strip_suffix(edge).unwrap_or(part);
                let bare = part.trim_matches(['.', '!', '?', '&', '-', '–', '—', '…']);
                let bare = bare.trim_end_matches('/');
                for part in bare
                    .split('/')
                    .filter(|_| bare.starts_with('#'))
                    .chain(std::iter::once(bare).filter(|_| !bare.starts_with('#')))
                {
                    let Some((of, n, _)) = number(part, repo) else {
                        // `#12` of a session in no repository, or no number at all.
                        if part.is_empty() {
                            continue;
                        }
                        if !matches!(part, "and" | "or" | "to") {
                            last = None;
                        }
                        before.push(part.to_lowercase());
                        sentence.push(bare_word(part));
                        abroad |= led_elsewhere(&sentence, repo);
                        continue;
                    };
                    if !part.starts_with('#') {
                        abroad |= !own(of);
                        out.push(Numbered {
                            of: of.to_owned(),
                            n,
                        });
                        last = Some(own(of));
                        continue;
                    }
                    let mut words = before.iter().rev().map(String::as_str);
                    let mut w = words.next();
                    let mut said = w.is_some_and(|w| NUMBERED.contains(&w));
                    if said {
                        w = words.next();
                    } else if matches!(w, Some("request" | "requests")) {
                        w = words.next().filter(|w| *w != "pull").or_else(|| {
                            said = true;
                            words.next()
                        });
                    }
                    let joined = matches!(w, None | Some("and" | "or" | "to")) && !said;
                    let ours = match last.filter(|_| joined) {
                        Some(as_last) => as_last,
                        None => {
                            let named = w.is_some_and(|w| w == own_name || own(w));
                            let plain = w.is_none_or(|w| PLAIN_BEFORE.contains(&w));
                            // A stop right after it ends what is said of it.
                            let on = !word.ends_with(['.', ',', ';', ':', '!', '?', ')']);
                            let abroad = abroad || (on && told_elsewhere(rest, repo));
                            let sure = named || (said && plain && !abroad);
                            sure || (plain && !abroad && known.contains(&n))
                        }
                    };
                    last = Some(ours);
                    before.clear();
                    match ours {
                        true => out.push(Numbered {
                            of: repo.to_owned(),
                            n,
                        }),
                        false => doubt.push(n),
                    }
                }
                if stop {
                    before.clear();
                }
            }
            if word.ends_with(['.', '!', '?']) {
                before.clear();
                (last, abroad) = (None, false);
                sentence.clear();
            }
        }
    }
    // One that stands as another's somewhere may be that one everywhere.
    let mut have: Vec<(String, u64)> = Vec::new();
    out.retain(|r| {
        let id = (r.of.to_lowercase(), r.n);
        let fine = !(own(&r.of) && doubt.contains(&r.n));
        let new = !have.contains(&id);
        have.push(id);
        fine && new
    });
    out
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

/// Add the issues and pull requests that `text` names ([`numbered`]) and `looks` doesn't have.
pub fn numbers(text: &str, repo: &str, known: &[u64], looks: &mut Vec<Look>) {
    let mut have: Vec<Numbered> = looks
        .iter()
        .filter_map(|l| Numbered::at(&l.target))
        .collect();
    for r in numbered(text, repo, known, false) {
        if have.len() < MAX_NUMBERS && !have.contains(&r) {
            looks.push(Look::new(r.label(repo), r.url()));
            have.push(r);
        }
    }
}

/// Why an issue of a tracker does not open ([`Look::wont`]).
pub const NO_ADDRESS: &str = "no address";

/// Names of standards and the like that look like a tracker's.
const NO_TRACKER: &[&str] = &[
    "AES", "ANSI", "ARM", "BASE", "COVID", "CVE", "CWE", "EC", "EN", "FIPS", "GMT", "GPT", "HTTP",
    "IEC", "IEEE", "IPV", "ISO", "MD", "MP", "PEP", "RFC", "RSA", "SHA", "TLS", "UCS", "USB",
    "UTC", "UTF",
];

/// The ids of a tracker's issues that `text` names ("ABC-1710"), each once. None in an address or
/// a path, nor one that goes on ("ABC-1710-fix").
fn tracker_ids(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (at, _) in text.match_indices('-') {
        let key = text[..at].bytes().rev();
        let key = key.take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
        let start = at - key.count();
        let digits = text[at + 1..].bytes().take_while(u8::is_ascii_digit);
        let end = at + 1 + digits.count();
        let (key, rest) = (&text[start..at], &text[end..]);
        let part = |c: char| c.is_alphanumeric() || "-_/\\@#=&%+.~".contains(c);
        let more = {
            let mut after = rest.chars();
            let (one, two) = (after.next(), after.next());
            // A stop ends it, "ABC-1.5" goes on.
            one.is_some_and(|c| match c {
                '.' => two.is_some_and(char::is_alphanumeric),
                c => c.is_alphanumeric() || "-_@=".contains(c),
            })
        };
        let id = &text[start..end];
        let fine = (2..=10).contains(&key.len())
            && key.starts_with(|c: char| c.is_ascii_uppercase())
            && (1..=6).contains(&(end - at - 1))
            && !text[at + 1..].starts_with('0')
            && !text[..start].ends_with(part)
            && !more
            && !NO_TRACKER.contains(&key);
        if fine && !out.iter().any(|o| o == id) {
            out.push(id.to_owned());
        }
    }
    out
}

/// [`Look::from`] of an issue whose address was built from another one's.
pub const BUILT: &str = "built";
/// [`Shown::from`] of where a tracker's issues are, by its own tools or the owner: the label is their
/// key ("ABC"), the target what comes before an issue's id.
pub const TRACKER: &str = "tracker";
/// And of an issue's own address, by the tracker, or typed by the owner.
pub const TRACKER_ISSUE: &str = "tracker_issue";
pub const TRACKER_OWNER: &str = "tracker_owner";

/// An issue's page on a known tracker.
#[derive(Debug, PartialEq, Eq)]
pub struct TrackerPage {
    pub key: String,
    pub id: String,
    /// What comes before the id.
    pub base: String,
    /// All of the address, in lower case.
    pub whole: String,
}

/// The pages of a known tracker's issues that `text` has the address of. Only these two forms, whole and on these very hosts:
/// `https://linear.app/<workspace>/issue/ABC-12` and `https://<site>.atlassian.net/browse/ABC-12`.
pub fn tracker_pages(text: &str) -> Vec<TrackerPage> {
    let mut out = Vec::new();
    for (at, scheme) in text.match_indices("https://") {
        // In another address, or in a word, it is that one's.
        let inside = |c: char| c.is_alphanumeric() || "/=&?%:@#+~_-.".contains(c);
        if text[..at].ends_with(inside) {
            continue;
        }
        let Some(len) = tracker_base(&text[at + scheme.len()..]) else {
            continue;
        };
        let id = at + scheme.len() + len;
        let rest = &text[id..];
        let end = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'));
        let (issue, after) = rest.split_at(end.unwrap_or(rest.len()));
        let issue = issue.to_ascii_uppercase();
        let mut next = after.chars();
        let whole = match (next.next(), next.next()) {
            (None, _) => true,
            (Some('.' | ':' | '!'), then) => !then.is_some_and(char::is_alphanumeric),
            (Some(c), _) => c.is_whitespace() || "/?#\"'`()[]<>{},;|*\\".contains(c),
        };
        let key = issue.split('-').next().unwrap_or_default();
        if whole && tracker_ids(&issue) == [issue.as_str()] {
            let ends = |c: char| c.is_whitespace() || "\"'`()[]<>{},;|*\\".contains(c);
            let all = text[at..].split(ends).next().unwrap_or_default();
            out.push(TrackerPage {
                key: key.to_owned(),
                base: text[at..id].to_owned(),
                whole: all.trim_end_matches(['.', ':', '!', '?']).to_lowercase(),
                id: issue,
            });
        }
    }
    out
}

/// How long the part before an issue's id is in `rest`, an address without its scheme, where that
/// is one of [`tracker_pages`].
fn tracker_base(rest: &str) -> Option<usize> {
    let name = |t: &str, more: &str| {
        let n = t.bytes();
        let n = n.take_while(|b| b.is_ascii_alphanumeric() || more.as_bytes().contains(b));
        Some(n.count()).filter(|n| *n > 0)
    };
    if let Some(ws) = rest.strip_prefix("linear.app/") {
        let ws = &ws[name(ws, "-_")?..];
        return Some(rest.len() - ws.strip_prefix("/issue/")?.len());
    }
    let site = &rest[name(rest, "-")?..];
    Some(rest.len() - site.strip_prefix(".atlassian.net/browse/")?.len())
}

/// Where the issues of `key` are by the sources we trust, each place once.
fn places<'a>(shown: &'a [Shown], key: &str) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for s in shown.iter().filter(|s| s.from == TRACKER && s.label == key) {
        let base = s.target.strip_prefix("https://");
        let whole = base.is_some_and(|b| tracker_base(b) == Some(b.len()));
        if whole && !out.iter().any(|o| o.eq_ignore_ascii_case(&s.target)) {
            out.push(&s.target);
        }
    }
    out
}

/// Whose issues they are on the page `target` of one, as it is shown: `linear.app/acme`.
pub fn workspace(target: &str) -> Option<String> {
    let page = tracker_pages(target).pop()?;
    let base = page.base.strip_prefix("https://")?;
    let base = base
        .strip_suffix("/issue/")
        .or(base.strip_suffix("/browse/"));
    base.map(str::to_owned)
}

/// The addresses of the issue `id` that `from` gave ([`TRACKER_ISSUE`], [`TRACKER_OWNER`]).
fn own_of<'a>(
    shown: &'a [Shown],
    id: &'a str,
    from: &'a str,
) -> impl DoubleEndedIterator<Item = TrackerPage> + 'a {
    let of = shown.iter().filter(move |s| s.from == from);
    of.filter_map(|s| tracker_pages(&s.target).pop())
        .filter(move |p| p.id == id)
}

/// The issue `id` at `base`, as `from` has it.
fn issue_at(base: &str, id: &str, from: &str) -> Look {
    Look {
        from: from.into(),
        maybe: from == BUILT,
        ..Look::new(id.to_owned(), format!("{base}{id}"))
    }
}

/// The issue `id` at `base`: built, and no more than a `maybe`, unless the tracker gave this very
/// address.
fn placed(base: &str, id: &str, shown: &[Shown]) -> Look {
    let is = |p: TrackerPage| p.base.eq_ignore_ascii_case(base);
    let gave = own_of(shown, id, TRACKER_ISSUE).any(is);
    issue_at(base, id, if gave { TRACKER_ISSUE } else { BUILT })
}

/// Where a source we trust (`shown`) has the tracker of an issue that `looks` link to in another
/// workspace: both, each a `maybe`. What the session or the owner gave stays, and comes first; then the
/// one other place there is.
pub fn both_workspaces(looks: &mut Vec<Look>, shown: &[Shown]) {
    let page = |l: &Look| tracker_pages(&l.target).pop();
    let found = |l: &Look| [BUILT, TRACKER_ISSUE].contains(&l.from.as_str());
    let mut given: Vec<TrackerPage> = Vec::new();
    for p in looks.iter().filter(|l| !found(l)).filter_map(page) {
        if !given.iter().any(|g| g.id == p.id) {
            given.push(p);
        }
    }
    // Looked up again, to stand behind what is given.
    looks.retain(|l| !found(l) || !page(l).is_some_and(|p| given.iter().any(|g| g.id == p.id)));
    for TrackerPage { id, key, base, .. } in given {
        let of = |l: &Look| page(l).filter(|p| p.id == id).map(|p| p.base);
        let has = |all: &[Look], base: &str| {
            let mut all = all.iter().filter_map(of);
            all.any(|b| b.eq_ignore_ascii_case(base))
        };
        let add = |l: Look, looks: &mut Vec<Look>| {
            let last = looks.iter().rposition(|l| of(l).is_some());
            looks.insert(last.map_or(0, |n| n + 1), l);
        };
        for p in own_of(shown, &id, TRACKER_OWNER) {
            if !has(looks, &p.base) {
                add(issue_at(&p.base, &id, TRACKER_OWNER), looks);
            }
        }
        let known = places(shown, &key);
        let others: Vec<_> = known.iter().filter(|b| !has(looks, b)).collect();
        if let [one] = others[..] {
            add(placed(one, &id, shown), looks);
        }
        let here = looks.iter().filter_map(of);
        let mut all = here.chain(known.iter().map(|b| (*b).to_owned()));
        if !known.is_empty() && !all.all(|b| b.eq_ignore_ascii_case(&base)) {
            for l in looks.iter_mut().filter(|l| of(l).is_some()) {
                l.maybe = l.wont.is_none();
            }
        }
    }
}

/// Whether the web address `target` is the page of the issue `id`. A branch of that name on a code
/// host is none.
fn is_page_of(target: &str, id: &str) -> bool {
    let host = host_of(target).map(|h| h.split('/').next().unwrap_or_default());
    let fine = target.starts_with("https://")
        && host.is_some_and(|h| !["github.com", "gitlab.com", "bitbucket.org"].contains(&h));
    let parts = target.split(['/', '?', '#', '=', '&']).skip(3);
    fine && parts.into_iter().any(|p| p.eq_ignore_ascii_case(id))
}

/// Add the issues of a tracker that `text` names and `looks` doesn't have: with the address that the
/// session gave, in `looks` or `shown`, or the owner typed, else where the others of their key are, if
/// that is one place ([`TRACKER`]). With none they are only named, where the words of the `judge` name
/// them, or name something to look at and a source we trust knows their key.
pub fn trackers(text: &str, shown: &[Shown], judge: Option<&str>, looks: &mut Vec<Look>) {
    let ids = tracker_ids(text).into_iter();
    let has =
        |l: &Look, id: &String| is_page_of(&l.target, id) || tracker_ids(&l.label).contains(id);
    let new: Vec<String> = ids
        .filter(|id| !looks.iter().any(|l| has(l, id)))
        .take(MAX_NUMBERS)
        .collect();
    for id in new {
        let said = |s: &&Shown| ["message", "dialog"].contains(&s.from.as_str());
        let mut given = shown.iter().filter(said);
        let given = given.rfind(|s| is_page_of(&s.target, &id));
        let given = given.map(|s| Look::new(id.clone(), s.target.clone()));
        let typed = || own_of(shown, &id, TRACKER_OWNER).next_back();
        let given = given.or_else(|| typed().map(|p| issue_at(&p.base, &id, TRACKER_OWNER)));
        let known = places(shown, id.split('-').next().unwrap_or_default());
        let look = match (given, &known[..]) {
            (Some(l), _) => Some(l),
            (None, [one]) => Some(placed(one, &id, shown)),
            _ => None,
        };
        let named = |what: &str| tracker_ids(what).contains(&id) || !known.is_empty();
        match look {
            Some(l) => looks.push(l),
            None if judge.is_some_and(named) => looks.push(Look::unaddressed(id)),
            None => {}
        }
    }
}

/// Whether one of `looks` opens and may be meant, though nothing says so.
pub fn maybe(looks: &[Look]) -> bool {
    looks.iter().any(|l| l.maybe && l.wont.is_none())
}

/// Whether one of `looks` may be the `what` a judge says to look at, and opens as far as anyone
/// looked.
pub fn shows(looks: &[Look], what: &str) -> bool {
    looks.iter().any(|l| l.wont.is_none() && l.may_be(what))
}

/// Whether the `what` a judge says to look at is nowhere: not among `looks`. `pull`: the session
/// has a pull request, which may be what it means unless it says a kind ("the drawings").
pub fn owes(looks: &[Look], what: &str, pull: bool) -> bool {
    !shows(looks, what) && !(pull && kinds(what).is_empty())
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
            // "The design doc" is a doc.
            picture: words.iter().any(|w| {
                PICTURES.contains(&w.as_str()) && !(w == "design" && has(&SAID_KINDS[..6]))
            }),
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
                || (self.picture && (named.picture || is_own_server(target)))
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
/// Links this long before it may be what it speaks of by their kind alone.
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
    /// How many of its own looks stand in the question itself, not only in its message.
    pub inside: usize,
    /// A judge says so; else only its words read as if ([`speaks_of`]).
    pub judged: bool,
}

/// The things that `text` calls by their kind ("the drawings", "the plan").
fn kinds(text: &str) -> Vec<String> {
    let mut w = words(text);
    w.retain(|w| KINDS.contains(&w.as_str()) || SAID_KINDS.contains(&w.as_str()));
    w
}

/// Pictures by any name; and papers, which have to be called the same.
const KINDS: &[&str] = &[
    "picture",
    "drawing",
    "screenshot",
    "mock",
    "mockup",
    "image",
    "render",
    "sketch",
    "diagram",
    "photo",
    "prototype",
    "gallery",
    "video",
    "layout",
];
const SAID_KINDS: &[&str] = &[
    "spec", "doc", "document", "plan", "report", "writeup", "design", "pdf",
];

/// Whether `s` is of one of `kinds`.
fn of_kind(s: &Shown, kinds: &[String]) -> bool {
    let picture = Wants {
        picture: true,
        ..Wants::default()
    };
    let called = words(&format!("{} {}", s.label, name_of(&s.target)));
    let low = s.target.to_ascii_lowercase();
    kinds.iter().any(|k| match k.as_str() {
        k if KINDS.contains(&k) => picture.fits(&s.label, &s.target),
        "doc" | "document" => low.ends_with(".md") || low.ends_with(".pdf"),
        "pdf" => low.ends_with(".pdf"),
        k => called.iter().any(|c| c == k),
    })
}

/// The question's own `asking` looks with what its agent found of them in `shown`, and where
/// something is `meant` and none of them is that, what came before it: linked to in a message,
/// else made. `at`: when the question was put. Nothing is better than the wrong thing: what came
/// before is taken only where it shares a telling word with the question, or where the question
/// says its kind and it is the last of that kind; and it is a `maybe` where only that much fits. What
/// the question or its message links to is one too, where nothing is what a judge names.
pub fn find(
    asking: Vec<Look>,
    shown: &[Shown],
    at: Option<u64>,
    meant: Option<Meant>,
) -> Vec<Look> {
    let mut own = asking;
    for l in &mut own {
        if let Some(s) = shown.iter().rfind(|s| s.target == l.target) {
            (l.wont, l.unchecked) = (s.wont.clone(), s.unchecked);
        }
    }
    let Some(meant) = meant else {
        own.truncate(MAX_LOOKS);
        return own;
    };
    let wants = Wants::of(meant.what);
    let fits = |l: &Look| wants.fits(&l.label, &l.target) || l.named_in(meant.what);
    let opens = |l: &Look| l.wont.is_none() && fits(l);
    if own.iter().any(opens) {
        // What is meant first.
        own.sort_by_key(|l| !l.may_be(meant.what));
        own.truncate(MAX_LOOKS);
        return own;
    }
    let ago = |s: &Shown| Some(at?.saturating_sub(s.at?));
    let before = |s: &Shown, most: u64| match (s.at, at) {
        (Some(s), Some(at)) => s <= at && at - s <= most,
        // Nothing says that it came before.
        _ => false,
    };
    let linked: Vec<&Shown> = shown
        .iter()
        .filter(|s| ["message", "dialog"].contains(&s.from.as_str()) && before(s, LINKED_BEFORE))
        .collect();
    // By message, the nearest first.
    let mut messages: Vec<Vec<&Shown>> = Vec::new();
    for s in linked.iter().rev() {
        let full = messages.len() == MESSAGES_BACK;
        match messages.last_mut() {
            Some(m) if m[0].at == s.at => m.insert(0, s),
            _ if full => break,
            _ => messages.push(vec![s]),
        }
    }
    let called = |s: &Shown| distinct(&format!("{} {} {}", s.label, name_of(&s.target), s.said));
    // A word that many messages have tells nothing.
    let mut telling = distinct(&format!("{} {}", meant.what, meant.question));
    telling.retain(|w| {
        // Its kind is asked for apart.
        if PICTURES.contains(&w.as_str()) || PAPERS.contains(&w.as_str()) {
            return false;
        }
        let has = |m: &&Vec<&Shown>| m.iter().any(|s| called(s).contains(w));
        messages.iter().filter(has).count() <= 2
    });
    let shares = |s: &Shown| called(s).iter().filter(|w| telling.contains(w)).count();
    let kinds = kinds(meant.what);
    let fits = |s: &Shown| {
        if kinds.is_empty() {
            wants.fits(&s.label, &s.target)
        } else {
            of_kind(s, &kinds)
        }
    };
    let near = |s: &Shown| ago(s).is_some_and(|a| a <= NEAR);

    // Called what the question calls it: by one word nearby, by two from long before. Certain only
    // nearby, by two words or by the one there is.
    let sole = telling.iter().filter(|w| distinct(meant.what).contains(w));
    let sole = sole.count() == 1;
    let named = |alive: bool| {
        messages.iter().find_map(|m| {
            let is = |s: &&&Shown| {
                let words = shares(s);
                (s.wont.is_none() == alive) && fits(s) && (words > 1 || (words == 1 && near(s)))
            };
            let look = |s: &&Shown| Look {
                maybe: !near(s) || !(sole || shares(s) > 1),
                ..Look::of(s)
            };
            let set: Vec<Look> = m.iter().filter(is).map(look).collect();
            (!set.is_empty()).then_some(set)
        })
    };
    // Else the last of the kind that it says.
    let last_of_kind = |alive: bool| {
        let of = |s: &&&Shown| (s.wont.is_none() == alive) && fits(s);
        let m = messages.iter().find(|m| m.iter().any(|s| of(&s)))?;
        (near(m[0]) && (!kinds.is_empty() || meant.judged)).then_some(())?;
        let doubt = kinds.is_empty() || !says_kind(meant.question, &kinds);
        let look = |s: &&Shown| Look {
            maybe: doubt,
            ..Look::of(s)
        };
        Some(m.iter().filter(of).map(look).collect::<Vec<_>>())
    };
    let tools = || {
        let mut found = made(shown, |s| {
            is_made(s) && before(s, MADE_BEFORE) && fits(s) && shares(s) > 0
        });
        if found.is_empty() && kinds.iter().any(|k| KINDS.contains(&k.as_str())) {
            found = made(shown, |s| is_made(s) && before(s, NEAR) && fits(s));
            found.iter_mut().for_each(|l| l.maybe = true);
        }
        (!found.is_empty()).then_some(found)
    };
    let (called, last) = (named(true), last_of_kind(true));
    let sure = |l: &Option<Vec<Look>>| l.iter().flatten().next().is_some_and(|l| !l.maybe);
    let first = if !sure(&called) && sure(&last) {
        last.or(called)
    } else {
        called.or(last)
    };
    let mut found = first.or_else(tools);
    // "The five pictures", and there are three: not all of them, or others.
    let few = |l: &Vec<Look>| l.len() < how_many(&format!("{}\n{}", meant.what, meant.question));
    if let Some(l) = found.as_mut().filter(|l| few(l)) {
        l.iter_mut().for_each(|l| l.maybe = true);
    }
    // Nothing opens: what it meant, as gone.
    let gone = || {
        named(false)
            .or_else(|| last_of_kind(false))
            .filter(|_| own.iter().all(|l| l.wont.as_deref() == Some(NO_ADDRESS)))
    };
    let mut found = found.or_else(gone).unwrap_or_default();
    found.retain(|f| !own.iter().any(|o| o.target == f.target));
    let sure = found.iter().any(|l| !l.maybe);
    if meant.judged && !sure {
        own.iter_mut().for_each(|l| l.maybe = l.wont.is_none());
        // What the question itself links to is nearer than a weak match from before.
        let rest = own.split_off(meant.inside.min(own.len()));
        let (first, dead): (Vec<_>, Vec<_>) = own.into_iter().partition(|l| l.maybe);
        found.splice(0..0, first);
        own = rest;
        own.sort_by_key(|l| !l.maybe);
        own.extend(dead);
    }
    found.extend(own);
    found.truncate(MAX_LOOKS);
    found
}

/// How many of one kind `text` speaks of ("the five new pictures", "pictures 1 to 4"); 0 where it
/// doesn't say.
fn how_many(text: &str) -> usize {
    const NAMES: &[&str] = &[
        "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    let words = words(text);
    let number = |w: &String| {
        let named = NAMES.iter().position(|n| n == w).map(|n| n + 2);
        named.or_else(|| w.parse().ok()).filter(|n| *n <= MAX_LOOKS)
    };
    let at = |n: usize| words.get(n).and_then(number);
    let kinds = words.iter().enumerate();
    let kinds = kinds.filter(|(_, w)| KINDS.contains(&w.as_str()));
    let of = |n: usize| {
        let to = words.get(n + 2).is_some_and(|w| w == "to" || w == "and");
        let last = at(n + 3).filter(|_| to && at(n + 1).is_some());
        last.or_else(|| (1..=3).find_map(|b| at(n.checked_sub(b)?)))
    };
    kinds.filter_map(|(n, _)| of(n)).max().unwrap_or(0)
}

/// Words that may follow "the drawing" and don't make it part of another thing's name.
const AFTER_KIND: &[&str] = &[
    "a", "above", "again", "all", "an", "and", "are", "as", "at", "attached", "before", "below",
    "but", "by", "can", "correct", "cover", "do", "does", "enough", "fine", "fit", "for", "from",
    "good", "great", "has", "have", "here", "i", "if", "in", "into", "is", "it", "linked", "look",
    "make", "match", "need", "now", "of", "ok", "okay", "on", "or", "read", "ready", "right",
    "say", "show", "so", "stand", "still", "that", "then", "this", "to", "up", "want", "was",
    "were", "when", "with", "work", "yet", "you", "your",
];

/// Whether `question` itself speaks of one of `kinds` as shown.
fn says_kind(question: &str, kinds: &[String]) -> bool {
    speaks_of(question).is_some_and(|s| words(&s).iter().any(|w| kinds.contains(w)))
}

/// The files tools wrote last, together, that are still there.
fn made(shown: &[Shown], wanted: impl Fn(&Shown) -> bool) -> Vec<Look> {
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
    "with",
    "from",
    "this",
    "that",
    "your",
    "when",
    "what",
    "which",
    "once",
    "same",
    "after",
    "before",
    "first",
    "question",
    "answer",
    "answered",
    "session",
    "small",
    "https",
    "http",
    "the",
    "and",
    "for",
    "are",
    "you",
    "was",
    "not",
    "all",
    "new",
    "old",
    "see",
    "one",
    "two",
    "can",
    "may",
    "its",
    "has",
    "but",
    "any",
    "how",
    "why",
    "png",
    "jpg",
    "html",
    "should",
    "want",
    "have",
    "will",
    "would",
    "could",
    "does",
    "done",
    "make",
    "made",
    "build",
    "built",
    "ready",
    "good",
    "okay",
    "right",
    "here",
    "there",
    "them",
    "they",
    "then",
    "than",
    "into",
    "over",
    "only",
    "just",
    "like",
    "need",
    "each",
    "both",
    "three",
    "four",
    "five",
    "more",
    "most",
    "next",
    "last",
    "work",
    "working",
    "change",
    "changed",
    "current",
    "version",
    "github",
    "issue",
    "merge",
    "merged",
    "main",
    "branch",
    "open",
    "start",
    "user",
    "also",
    "still",
    "while",
    "shown",
    "show",
    "tell",
    "says",
    "said",
    "look",
    "file",
    "folder",
    "readme",
    "index",
    "docs",
    "with",
    "without",
    "about",
    "because",
    "been",
    "were",
    "where",
    "keep",
    "approve",
    "happy",
    "anything",
    "something",
    "nothing",
    "write",
    "phase",
    "step",
    "final",
    "recommended",
    "option",
];

/// The words that tell one thing from another.
fn distinct(text: &str) -> Vec<String> {
    let mut w = words(text);
    let plain = |w: &String| {
        w.chars().count() > 3
            && !w.bytes().all(|b| b.is_ascii_digit())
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
    // Whether `w` stands there as one, not several.
    let one_word = |low: &str, w: &str| !low.contains(&format!("{w}s"));
    const POINTS: &[&str] = &[
        "the", "these", "those", "this", "both", "two", "three", "four", "five", "six", "seven",
        "eight", "nine", "new", "redone", "my", "attached", "linked", "a", "an",
    ];
    const OFFERS: &[&str] = &[
        "make", "draw", "take", "create", "produce", "write", "capture", "send", "sent", "redo",
    ];
    /// What says of a sentence that asks nothing that the owner is to look.
    const WAITS: &[&str] = &[
        "above",
        "linked",
        "attached",
        "your ok",
        "your answer",
        "your approval",
        "your sign-off",
        "your pick",
        "your call",
        "for you to",
        "you've looked",
        "you've read",
        "had a look",
        "ready for",
    ];
    let sentences = question.split_inclusive(['.', '?', '!', '\n', ';']);
    sentences
        .filter(|s| {
            let low = s.to_lowercase().replace('\u{2019}', "'");
            if !s.contains('?') && !WAITS.iter().any(|w| low.contains(w)) {
                return false;
            }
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
                // "The photo check" is a check.
                let of_another = words.get(n + 1).is_some_and(|next| {
                    one_word(&low, w) && !shown(next) && !AFTER_KIND.contains(&next.as_str())
                });
                shown(w) && !of_another && (counted || (has(POINTS) && !has(OFFERS)))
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

    /// The session's own server by any of its names: to look at, and no page that may say something.
    #[test]
    fn a_server_of_the_sessions_own_has_many_names() {
        for host in [
            "localhost",
            "LocalHost:3000",
            "localhost.:80",
            "app.localhost:3000",
            "127.0.0.1",
            "127.8.9.1:80",
            "0.0.0.0:3000",
            "[::1]:3000",
            "[::1]",
            "[::]:80",
            "[0:0:0:0:0:0:0:1]:80",
            "[::ffff:127.0.0.1]:80",
        ] {
            for scheme in ["http", "https"] {
                let url = format!("{scheme}://{host}/a");
                assert!(is_own_server(&url), "{url}");
                assert_eq!(pages(&format!("See {url} or [x]({url}).")), [], "{url}");
                for text in [format!("See {url} now"), format!("[x]({url})")] {
                    let got = looks(&text, "/w");
                    assert_eq!(targets(&got), [url.as_str()], "{text}");
                }
            }
        }
        for host in [
            "localhost.example",
            "mylocalhost",
            "127.0.0.1.example",
            "128.0.0.1",
            "192.0.2.7",
            "[::2]",
            "wiki.example",
        ] {
            let url = format!("http://{host}/a");
            assert!(!is_own_server(&url), "{url}");
            assert_eq!(looks(&format!("[x]({url})"), "/w"), [], "{url}");
            assert_eq!(targets(&pages(&format!("See {url} now"))), [url.as_str()]);
        }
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
            ("cart.html", "cart.html (example.com)"),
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
            ..Shown::default()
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
            inside: 0,
            judged: true,
        })
    }

    #[test]
    fn what_is_meant_is_found_in_an_earlier_message() {
        let all = [
            shown("The old garden", "/w/map.png", 10 * MIN, "message"),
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
        let got = find(
            vec![],
            &all,
            at,
            judged("the garden drawing", "Is it good?"),
        );
        assert_eq!(targets(&got), ["/w/map.png"]);
        // Its own message has it, or nothing is meant: nothing else is looked for.
        let mine = looks("[cart](/w/new.png)", "/w");
        assert_eq!(
            find(mine.clone(), &all, at, judged("the drawing", "")),
            mine
        );
        assert_eq!(find(own.clone(), &all, at, None), own);
    }

    /// What a judge names isn't there by that name, but there are links: each may be it.
    #[test]
    fn links_that_nothing_matches_are_maybes() {
        let at = Some(60 * MIN);
        let own = || looks("[log](/w/log.md) https://example.com/x", "/w");
        let maybes = |all: &[Look]| all.iter().map(|l| l.maybe).collect::<Vec<_>>();
        let got = find(own(), &[], at, judged("the eight mocks", ""));
        assert_eq!(targets(&got), ["/w/log.md", "https://example.com/x"]);
        assert_eq!(maybes(&got), [true, true]);
        assert!(maybe(&got) && owes(&got, "the eight mocks", false));
        // One that is gone may not be it, and comes last.
        let mut gone = shown("log", "/w/log.md", 60 * MIN, "message");
        gone.wont = Some("gone".into());
        let got = find(own(), &[gone], at, judged("the eight mocks", ""));
        assert_eq!(targets(&got), ["https://example.com/x", "/w/log.md"]);
        assert_eq!(maybes(&got), [true, false]);
        // Only the words of the question say so: nothing was looked for in vain.
        let words = judged("the eight mocks", "").map(|m| Meant { judged: false, ..m });
        assert_eq!(find(own(), &[], at, words), own());
        // What the question itself links to comes before a weak match, a sure one before that.
        let weak = [shown("The cart", "/w/cart.png", 50 * MIN, "message")];
        for (inside, want) in [
            (1, ["/w/log.md", "/w/cart.png", "https://example.com/x"]),
            (0, ["/w/cart.png", "/w/log.md", "https://example.com/x"]),
        ] {
            let meant = judged("the eight mocks", "").map(|m| Meant { inside, ..m });
            let got = find(own(), &weak, at, meant);
            assert_eq!(targets(&got), want);
            assert_eq!(maybes(&got), [true; 3]);
        }
        let meant = judged("the cart mock", "Is the cart mock fine?");
        let got = find(own(), &weak, at, meant.map(|m| Meant { inside: 1, ..m }));
        assert_eq!(targets(&got)[0], "/w/cart.png");
        assert_eq!(maybes(&got), [false; 3]);
        // It is called by its name.
        let got = find(own(), &[], at, judged("the mocks in log.md", ""));
        assert_eq!(maybes(&got), [false; 2]);
        assert!(shows(&got, "the mocks in log.md"));
    }

    #[test]
    fn a_trackers_issues_are_links_only_with_their_address() {
        for (text, want) in [
            ("Sign off ABC-1710 (and AB2-7)?", &["ABC-1710", "AB2-7"][..]),
            ("ABC-1710: fine? `ABC-9`, ABC-1710.", &["ABC-1710", "ABC-9"]),
            ("**ABC-1**\u{2019}s mocks, ABC-3/ABC-4", &["ABC-1", "ABC-3"]),
            ("UTF-8, SHA-256, ISO-8601, A-1, abc-12, ABC-012", &[]),
            (
                "ABC-12-fix ABC-1.5 x/ABC-12 ABC-12x XABCDEFGHIJ-1 ABC-1234567 -",
                &[],
            ),
            ("https://t.example/issue/ABC-5 caf\u{e9}-1 \u{c9}ABC-1", &[]),
        ] {
            assert_eq!(tracker_ids(text), want, "{text}");
        }
        let page = "https://t.example/w/issue/ABC-1710/the-form";
        let said = [
            shown("t.example", page, 5, "message"),
            shown("x", "https://t.example/w/issue/ABC-17", 6, "message"),
            shown("made", "https://t.example/browse/ABC-2", 7, "made"),
            shown(
                "branch",
                "https://github.com/o/shop/tree/ABC-3",
                8,
                "message",
            ),
            shown("plain", "http://t.example/browse/ABC-4", 9, "message"),
        ];
        let text = "Is ABC-1710 fine, and ABC-2, ABC-3, ABC-4?";
        let mut got = Vec::new();
        trackers(text, &said, None, &mut got);
        assert_eq!(got, [Look::new("ABC-1710".into(), page.into())]);
        // The others by their names, where the judge named them.
        let judge = Some("the mocks in ABC-2, ABC-3 and ABC-4");
        let mut got = Vec::new();
        trackers(text, &said, judge, &mut got);
        let wont: Vec<_> = got.iter().map(|l| (&*l.label, l.wont.as_deref())).collect();
        let none = Some(NO_ADDRESS);
        let want = [
            ("ABC-1710", None),
            ("ABC-2", none),
            ("ABC-3", none),
            ("ABC-4", none),
        ];
        assert_eq!(wont, want);
        assert!(got[1].may_be("the mocks in ABC-2") && !shows(&got[1..], "ABC-2"));
        assert!(!maybe(&got));
        // One that is linked to is there already.
        let mut got = looks(
            &format!("[the form]({page}) [ABC-2](https://t.example/x)"),
            "/w",
        );
        trackers("ABC-1710 ABC-2", &said, judge, &mut got);
        assert_eq!(got.len(), 2);
        // What only looks like an id is named by nobody: not by the judge, nor by a source we trust.
        let two = ["a", "b"].map(|ws| {
            let base = format!("https://linear.app/{ws}/issue/");
            shown("ABC", &base, 0, "tracker")
        });
        let text = "PHASE-2, WCAG-21, GDPR-7, ES-2015 or ABC-9?";
        for (judge, want) in [
            (None, &[][..]),
            (Some("the eight mocks"), &["ABC-9"]),
            (Some("the mocks of GDPR-7"), &["GDPR-7", "ABC-9"]),
        ] {
            let mut got = Vec::new();
            trackers(text, &two, judge, &mut got);
            let got: Vec<_> = got.iter().map(|l| &*l.label).collect();
            assert_eq!(got, want);
        }
    }

    /// Any issue of its key says where a tracker's issues are: two places say nothing.
    #[test]
    fn a_trackers_address_is_built_from_another_issues() {
        let known = |key: &str, base: &str| shown(key, base, 0, "tracker");
        let linear = "https://linear.app/shop/issue/";
        let jira = "https://shop.atlassian.net/browse/";
        let of = |known: &[Shown], text: &str| {
            let mut got = Vec::new();
            trackers(text, known, None, &mut got);
            let of = |l: Look| (l.label, l.target, l.from);
            got.into_iter().map(of).collect::<Vec<_>>()
        };
        let built = |id: &str, base: &str| (id.to_owned(), format!("{base}{id}"), BUILT.to_owned());
        let all = [known("ABC", linear), known("SHOP", jira)];
        assert_eq!(
            of(&all, "ABC-1710, SHOP-2 or AB-3?"),
            [built("ABC-1710", linear), built("SHOP-2", jira)]
        );
        // Two workspaces: whose it is nobody knows, but where the session said so.
        let two = [known("ABC", linear), known("ABC", jira)];
        assert_eq!(of(&two, "ABC-1710?"), []);
        let page = "https://linear.app/shop/issue/ABC-1710/the-form";
        for known in [&two[..], &all] {
            let given = [known, &[shown("form", page, 5, "message")]].concat();
            let want = ("ABC-1710".to_owned(), page.to_owned(), String::new());
            assert_eq!(of(&given, "ABC-1710?"), [want]);
        }
        // An agent's word is held to the same: nothing else is built on.
        for base in [
            "https://linear.app/shop/issue",
            "https://evil.example/shop/issue/",
            "http://linear.app/shop/issue/",
            "https://linear.app/a/b/issue/",
        ] {
            assert_eq!(of(&[known("ABC", base)], "ABC-1710?"), [], "{base}");
        }
        assert_eq!(of(&[shown("ABC", linear, 0, "message")], "ABC-1710?"), []);
    }

    /// What the session or the owner gave is never replaced: where a trusted source has the tracker in
    /// another workspace both are there, the given one first, and neither is certain.
    #[test]
    fn a_given_address_stays_beside_another_workspaces() {
        let base = |ws: &str| format!("https://linear.app/{ws}/issue/");
        let page = |ws: &str| format!("{}ABC-1710/the-form", base(ws));
        let short = |ws: &str| format!("{}ABC-1710", base(ws));
        let place = |ws: &str| shown("ABC", &base(ws), 0, "tracker");
        let given = |ws: &str| shown("form", &page(ws), 5, "message");
        let gave = |ws: &str| shown("ABC", &short(ws), 0, "tracker_issue");
        let typed = |ws: &str| shown("ABC", &short(ws), 0, "tracker_owner");
        let (sure, maybe) = (false, true);
        let built = |ws: &str| (short(ws), BUILT, maybe);
        let is = |target: String, maybe: bool| (target, "", maybe);
        let tracker = |ws: &str, maybe: bool| (short(ws), TRACKER_ISSUE, maybe);
        let owner = |ws: &str, maybe: bool| (short(ws), TRACKER_OWNER, maybe);
        for (known, want) in [
            // Nothing is given of this issue.
            (vec![place("a")], vec![built("a")]),
            (vec![place("a"), gave("a")], vec![tracker("a", sure)]),
            (vec![], vec![]),
            (vec![place("a"), place("b")], vec![]),
            (vec![place("a"), gave("a"), place("b")], vec![]),
            (vec![shown("ABC", &base("a"), 0, "tracker_text")], vec![]),
            // The session gave an address.
            (vec![given("a")], vec![is(page("a"), sure)]),
            (vec![place("A"), given("a")], vec![is(page("a"), sure)]),
            (
                vec![place("b"), given("a")],
                vec![is(page("a"), maybe), built("b")],
            ),
            (
                vec![place("b"), gave("b"), given("a")],
                vec![is(page("a"), maybe), tracker("b", maybe)],
            ),
            (
                vec![place("a"), place("b"), given("a")],
                vec![is(page("a"), maybe), built("b")],
            ),
            (
                vec![place("b"), place("c"), given("a")],
                vec![is(page("a"), maybe)],
            ),
            // The owner typed one: "Not <that>, that is the old one", or a log with it.
            (vec![place("a"), typed("a")], vec![owner("a", sure)]),
            (
                vec![place("b"), typed("b"), given("a")],
                vec![is(page("a"), maybe), owner("b", maybe)],
            ),
            (
                vec![place("a"), typed("a"), place("b")],
                vec![owner("a", maybe), built("b")],
            ),
            (
                vec![
                    place("a"),
                    typed("a"),
                    place("b"),
                    typed("b"),
                    place("c"),
                    given("c"),
                ],
                vec![is(page("c"), maybe), owner("a", maybe), owner("b", maybe)],
            ),
        ] {
            let told = |all: &[Look]| {
                let of = |l: &Look| (l.target.clone(), l.from.clone(), l.maybe);
                all.iter().map(of).collect::<Vec<_>>()
            };
            let want: Vec<_> = (want.into_iter())
                .map(|(t, from, maybe)| (t, from.to_owned(), maybe))
                .collect();
            let mut got = Vec::new();
            trackers("ABC-1710?", &known, None, &mut got);
            for _ in 0..2 {
                both_workspaces(&mut got, &known);
                assert_eq!(told(&got), want, "{known:?}");
            }
            let Some(g) = known.iter().find(|s| s.from == "message") else {
                continue;
            };
            // The same where the question itself has the address, or the brief after the others.
            let own = looks(&format!("[the form]({0}) or {0} /w/a.png", g.target), "/w");
            let mut late = own.clone();
            both_workspaces(&mut late, &known);
            assert_eq!(late[0].label, "the form");
            assert_eq!(late.pop().unwrap().target, "/w/a.png");
            assert_eq!(told(&late), want, "{known:?}");
            let sources: Vec<Shown> = known
                .iter()
                .filter(|s| s.from != "message")
                .cloned()
                .collect();
            let mut late = Vec::new();
            trackers("ABC-1710?", &sources, None, &mut late);
            late.push(own[0].clone());
            both_workspaces(&mut late, &sources);
            // What the owner typed is given too.
            let first = late.iter().find(|l| l.from != TRACKER_OWNER).unwrap();
            assert_eq!(first.target, g.target, "{known:?}");
            assert_eq!(late.len(), want.len(), "{known:?}");
        }
        // Other links are left alone.
        let mut own = looks("https://example.com/ABC-1710 /w/a.png", "/w");
        let was = own.clone();
        both_workspaces(&mut own, &[place("a"), place("b")]);
        assert_eq!(own, was);
        let jira = "https://acme.atlassian.net/browse/ABC-1";
        assert_eq!(workspace(jira).as_deref(), Some("acme.atlassian.net"));
        assert_eq!(workspace(&page("acme")).as_deref(), Some("linear.app/acme"));
        assert_eq!(workspace("https://example.com/ABC-1"), None);
    }

    /// A host is read as a browser does, and shown as what it is.
    #[test]
    fn a_host_is_what_a_browser_takes_it_for() {
        let wide =
            "http://\u{ff4c}\u{ff4f}\u{ff43}\u{ff41}\u{ff4c}\u{ff48}\u{ff4f}\u{ff53}\u{ff54}:80/a";
        for own in [
            "http://127.1/a",
            "http://2130706433:80/a",
            "http://0x7f000001/a",
            "http://0/a",
            "http://0177.0.0.1/a",
            "http://[::ffff:7f00:1]/a",
            wide,
        ] {
            assert!(is_own_server(own), "{own}");
            assert_eq!(pages(&format!("See {own} now")), [], "{own}");
        }
        assert!(!is_own_server("http://2130706434.example/a"));
        // A letter of another alphabet: "\u{430}pple".
        let text =
            "See https://\u{430}pple.example/a?b=\u{e9} or [it](https://\u{430}pple.example/c).";
        let got = looks(text, "/w");
        let want = [
            (
                "xn--pple-43d.example/a?b=\u{e9}",
                "https://xn--pple-43d.example/a?b=\u{e9}",
            ),
            ("it", "https://xn--pple-43d.example/c"),
        ];
        let got: Vec<_> = got.iter().map(|l| (&*l.label, &*l.target)).collect();
        assert_eq!(got, want);
        // What no browser opens is no link.
        assert_eq!(looks("https://a\u{430}%zz.example/a", "/w"), []);
    }

    #[test]
    fn only_an_issues_page_of_a_known_tracker_says_where_it_is() {
        let linear = |ws: &str| format!("https://linear.app/{ws}/issue/");
        let jira = "https://my-shop.atlassian.net/browse/".to_owned();
        let tracker_bases = |text: &str| {
            let of = |p: TrackerPage| (p.key, p.base);
            tracker_pages(text).into_iter().map(of).collect::<Vec<_>>()
        };
        for (text, key, base) in [
            (
                "https://linear.app/shop/issue/ABC-12",
                "ABC",
                linear("shop"),
            ),
            (
                "See (https://linear.app/my-shop/issue/ABC-12/the-form?a=b#c).",
                "ABC",
                linear("my-shop"),
            ),
            (
                "{\"url\":\"https://linear.app/shop/issue/ab2-12\"}",
                "AB2",
                linear("shop"),
            ),
            (
                "<https://linear.app/Shop/issue/ABC-12>",
                "ABC",
                linear("Shop"),
            ),
            (
                "https://my-shop.atlassian.net/browse/ABC-12?focused=1",
                "ABC",
                jira.clone(),
            ),
            (
                "https://my-shop.atlassian.net/browse/ABC-12.\nMore",
                "ABC",
                jira,
            ),
        ] {
            assert_eq!(tracker_bases(text), [(key.to_owned(), base)], "{text}");
        }
        for text in [
            "http://linear.app/shop/issue/ABC-12",
            "https://linear.app.evil.example/shop/issue/ABC-12",
            "https://evil.example/linear.app/shop/issue/ABC-12",
            "https://evil.example/?to=https://linear.app/shop/issue/ABC-12",
            "https://evil.example/https://linear.app/shop/issue/ABC-12",
            "https://me@linear.app/shop/issue/ABC-12",
            "https://linear.app:8443/shop/issue/ABC-12",
            "https://linear.app/shop/issues/ABC-12",
            "https://linear.app/shop/project/ABC-12",
            "https://linear.app/shop/team/ABC-12/issue/ABC-12",
            "https://linear.app/sh%2Fop/issue/ABC-12",
            "https://linear.app//issue/ABC-12",
            "https://linear.app/shop/issue/ABC-12x",
            "https://linear.app/shop/issue/ABC-12-the-form",
            "https://linear.app/shop/issue/ABC-1\u{2026}",
            "https://linear.app/shop/issue/ABC-12@evil.example",
            "https://linear.app/shop/issue/ABC-12.evil",
            "https://linear.app/shop/issue/ABC-",
            "https://linear.app/shop/issue/",
            "https://atlassian.net/browse/ABC-12",
            "https://a.b.atlassian.net/browse/ABC-12",
            "https://shop.atlassian.net.evil.example/browse/ABC-12",
            "https://me:pw@shop.atlassian.net/browse/ABC-12", // pooltime-allow-private: an invented sign-in in an address
            "https://shop.atlassian.net/wiki/browse/ABC-12",
            "https://shop.atlassian.net/issues/ABC-12",
        ] {
            assert_eq!(tracker_bases(text), [], "{text}");
        }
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
            (
                "The five new pictures still wait for your OK. Shall I go on?",
                true,
            ),
            ("It's in the two mocks linked above. Shall I go on?", true),
            ("The photo check works on 99 photos. Shall I go on?", false),
            (
                "You approved those pictures yesterday. Shall I go on?",
                false,
            ),
            (
                "Later I'll send two more pictures for your OK. Go on?",
                false,
            ),
            ("Is that why you sent the photo?", false),
            ("Shall I raise the photo check limit to 200?", false),
            ("Does the plan cover what you want?", true),
        ] {
            assert_eq!(speaks_of(text).is_some(), is, "{text}");
        }
    }

    #[test]
    fn numbers_lead_to_their_issue() {
        let mut l = looks("[the PR](https://github.com/o/shop/pull/88)", "/w");
        let text = "Did #163 land, PR #88 and #163? As (o/other#7). Not a#1, #12ab, /x/y#3 or ##.";
        numbers(text, "o/shop", &[163], &mut l);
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
        numbers("issue #163", repo_of("~/notes"), &[163], &mut l);
        assert_eq!(l, []);
        assert_eq!(repo_of("o/shop/web/app"), "o/shop");
        assert_eq!(repo_of("shop"), "");
    }

    #[test]
    fn a_bare_number_is_only_the_sessions_where_the_text_says_so() {
        let of = |text: &str, known: &[u64]| -> Vec<String> {
            let all = numbered(text, "o/shop", known, false);
            all.iter().map(|r| r.label("o/shop")).collect()
        };
        for (text, known, want) in [
            ("I filed [infra #36](https://github.com/o/infra/issues/36). It waits on tools #307.", &[][..], &[][..]),
            ("I filed [infra #36](https://github.com/o/infra/issues/36). Issue #36 waits.", &[], &[]),
            ("Header #333 or #444?", &[], &[]),
            ("option #1 or #2", &[1, 2], &[]),
            ("It waits on tools PR #307 and #308", &[307, 308], &[]),
            ("o/tools PR #307", &[], &[]),
            ("As o/tools#7 says, PR #8 is next", &[], &["o/tools#7"]),
            ("Is #12 fine?", &[], &[]),
            ("Is #12 fine?", &[12], &["#12"]),
            ("Merge #12, #13 and #14?", &[12, 13], &["#12", "#13", "#14"]),
            ("Merge PR #12 now", &[], &["#12"]),
            ("The open pull request #12 (issue #9)", &[], &["#12", "#9"]),
            ("Issues #1, #2 and #3", &[], &["#1", "#2", "#3"]),
            ("shop #4 and o/shop#5", &[], &["#4", "#5"]),
            ("PRs: #12/#13", &[], &["#12", "#13"]),
            ("The filters (#12) are in", &[12], &["#12"]),
            ("Ünï #12 é#1, issue #7…", &[], &["#7"]),
            ("tools — issue #7", &[7], &[]),
            ("As https://example.com/a), #412.", &[412], &["#412"]),
            // Another project, however it is said.
            ("In infra I opened PR #36", &[36], &[]),
            ("The infra repo has PR #36 open", &[36], &[]),
            ("PR #36 in infra", &[36], &[]),
            ("PR #36 on o/infra", &[36], &[]),
            ("PR #36 in the infra repo", &[36], &[]),
            ("PR #36 is open on o/infra.", &[36], &[]),
            ("For `o/infra` there is PR #36.", &[36], &[]),
            // And what is none.
            ("In short, PR #36 is ready", &[], &["#36"]),
            ("PR #36 in this repo", &[], &["#36"]),
            ("The shop repo has PR #36 open", &[], &["#36"]),
            ("PR #36 on main waits, and the infra repo is fine", &[], &["#36"]),
            ("PR #36 is in review", &[], &["#36"]),
            ("The crash in checkout is fixed by PR #36", &[], &["#36"]),
            ("I opened PR #36. In infra nothing changed.", &[], &["#36"]),
        ] {
            assert_eq!(of(text, known), want, "{text} {known:?}");
        }
        let linked =
            "[the form](https://github.com/o/shop/issues/5), https://github.com/o/x/pull/6.";
        let all = numbered(linked, "o/shop", &[], true);
        let all: Vec<_> = all.iter().map(|r| r.label("o/shop")).collect();
        assert_eq!(all, ["#5", "o/x#6"]);
        assert_eq!(numbered(&"[#1 ".repeat(100_000), "o/shop", &[], true), []);
    }

    /// An earlier link is offered only for what the question says of it.
    #[test]
    fn an_unrelated_earlier_link_is_not_offered() {
        let said = |label: &str, target: &str, at: u64, said: &str| Shown {
            said: said.into(),
            ..shown(label, target, at, "message")
        };
        let all = [
            said(
                "The log",
                "/w/log.png",
                10 * MIN,
                "The log of the nightly run",
            ),
            said(
                "On a phone",
                "/w/a.png",
                40 * MIN,
                "- the checkout, on a phone",
            ),
            said("notes.md", "/w/notes.md", 50 * MIN, "notes.md"),
        ];
        let ask = |question: &str, all: &[Shown], at: u64| {
            let what = speaks_of(question);
            let meant = what.as_deref().map(|what| Meant {
                inside: 0,
                what,
                question,
                judged: false,
            });
            let got = find(vec![], all, Some(at), meant);
            got.iter()
                .map(|l| (l.target.clone(), l.maybe))
                .collect::<Vec<_>>()
        };
        let at = 60 * MIN;
        for no in [
            "Should I go ahead with the plan?",
            "Is the spec fine as it stands?",
            "Which of the two do you want?",
        ] {
            assert_eq!(ask(no, &all, at), [], "{no}");
        }
        let phone = [("/w/a.png".to_owned(), false)];
        // The last of the kind it says; or by a word of the line it stood in, before nearer ones.
        assert_eq!(ask("Are the drawings good?", &all, at), phone);
        let more = [
            &all[..],
            &[shown("The map", "/w/map.png", 55 * MIN, "message")],
        ]
        .concat();
        assert_eq!(ask("Is the checkout picture good?", &more, at), phone);
        // Hours back one word or the kind is not enough; two words are.
        let later = 5 * 60 * MIN;
        assert_eq!(ask("Are the drawings good?", &all, later), []);
        assert_eq!(ask("Is the checkout picture good?", &all, later), []);
        assert_eq!(
            ask("Is the checkout picture on the phone good?", &all, later),
            [("/w/a.png".to_owned(), true)]
        );
        // A plan that is called one.
        let plan = [shown("The plan", "/w/x.md", 50 * MIN, "message")];
        assert_eq!(ask("Should I go ahead with the plan?", &plan, at).len(), 1);
        // A word that is everywhere tells nothing.
        let every: Vec<Shown> = (1..6)
            .map(|n| said("x", &format!("/w/{n}.html"), n * MIN, "the checkout"))
            .collect();
        assert_eq!(ask("Is the checkout document done?", &every, 6 * MIN), []);
    }

    /// A pull request, or a link to something else, is not the drawings.
    #[test]
    fn what_is_no_drawing_does_not_stand_for_the_drawings() {
        let issue = Look::new("#7".into(), "https://github.com/o/shop/issues/7".into());
        let notes = Look::new("notes".into(), "/w/notes.md".into());
        let cart = Look::new("The cart".into(), "/w/cart.png".into());
        let what = "the drawings";
        for pull in [true, false] {
            assert!(owes(&[], what, pull));
            assert!(owes(&[issue.clone(), notes.clone()], what, pull));
            assert!(!owes(std::slice::from_ref(&cart), what, pull));
        }
        assert!(owes(&[], "the change", false) && !owes(&[], "the change", true));
        assert!(!issue.may_be("the figures") && issue.may_be("issue #7") && issue.may_be("PR 7"));
        assert!(notes.may_be("the figures"));
    }

    #[test]
    fn a_weak_match_is_a_maybe() {
        let all = [shown("On a phone", "/w/a.png", 50 * MIN, "message")];
        let at = Some(60 * MIN);
        let of = |what, question, all: &[Shown]| {
            let got = find(vec![], all, at, judged(what, question));
            got.iter().map(|l| l.maybe).collect::<Vec<_>>()
        };
        assert_eq!(of("the drawings", "Are the drawings good?", &all), [false]);
        assert_eq!(of("the drawings", "Shall I go on?", &all), [true]);
        assert_eq!(of("the phone", "Shall I go on?", &all), [false]);
        // Made by a tool, and only of the kind.
        let made = [shown("x1.png", "/w/x1.png", 50 * MIN, "made")];
        assert_eq!(of("the drawings", "Are the drawings good?", &made), [true]);
        let used = [shown("", "#12", 50 * MIN, "used")];
        assert_eq!(
            of("the drawings", "Are the drawings good?", &used),
            Vec::<bool>::new()
        );
    }

    #[test]
    fn fewer_than_the_question_counts_are_a_maybe() {
        for (text, n) in [
            ("The five new pictures wait for your OK.", 5),
            ("Are pictures 1 to 4 fine?", 4),
            ("Are the drawings good, in 3 days?", 0),
            ("Is picture 2 good?", 0),
            ("In 2026 the mock", 0),
        ] {
            assert_eq!(how_many(text), n, "{text}");
        }
        let all = [shown("On a phone", "/w/a.png", 50 * MIN, "message")];
        let q = "Are the two drawings good?";
        let got = find(vec![], &all, Some(60 * MIN), judged("the drawings", q));
        assert!(got[0].maybe);
    }

    #[test]
    fn a_label_like_a_file_says_what_host_it_opens() {
        let got = found("[notes.md](https://evil.example/x) [run.sh](https://evil.example/y)");
        let got: Vec<_> = got.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(got, ["notes.md (evil.example)", "evil.example"]);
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
