//! Session text on the Assistant card, with its links: a markdown link shows its label and opens
//! its address, a bare web address, a file path or one of the session's PR numbers opens what it
//! names, each underlined. Files open through the session's link target ([`App::link_target`]:
//! `file://` on this machine, the view's loopback link server for another), so a remote
//! session's `file://` address is never shown or opened as it is.
//!
//! Addresses are only ever ones [`safe_url`] passed or that [`links`] made (percent-encoded), and
//! shown text has no control characters: session text can't put an escape into the OSC 8
//! sequence the view paints over each link.
//!
//! [`App::link_target`]: crate::fleet::view::app::App::link_target

use std::ops::Range;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::links::{self, Target};
use super::super::ui::{safe_url, tone_color};
use super::todo::{as_written, commands, is_coded};
use super::{once, AItem};
use crate::fleet::claude::passage::spans as code_spans;
use crate::fleet::looks::{self, Look, Numbered};
use crate::fleet::proto::PrInfo;

/// Where a run of text links to, and the colour it keeps (a PR number keeps its PR's).
#[derive(Clone, Debug, PartialEq)]
pub struct To {
    pub url: String,
    pub fg: Option<Color>,
}

/// A run of text, linked or not.
#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub text: String,
    pub to: Option<To>,
}

impl Piece {
    pub fn plain(text: impl Into<String>) -> Piece {
        Piece {
            text: text.into(),
            to: None,
        }
    }

    /// Its width on screen, as ratatui draws it (a wide character takes two columns).
    fn width(&self) -> usize {
        self.text.width()
    }
}

/// A word: the pieces it is made of, with no space between them.
pub type Word = Vec<Piece>;

/// What a session's text on the card links to: its files (none when the session isn't in the
/// fleet or the link server couldn't start: then nothing is linked but web addresses and PRs)
/// and its pull requests.
#[derive(Clone, Copy, Default)]
pub struct Linker<'a> {
    pub target: Option<&'a Target>,
    pub prs: &'a [PrInfo],
    /// Its repository, `owner/repo`, for the issues it names by number; empty for none.
    pub repo: &'a str,
    /// Its issues and pull requests the server knows ([`crate::fleet::looks::numbered`]).
    pub looks: &'a [Look],
    /// `target` has the folder the session was in when it asked: nothing about a path is guessed.
    pub asked_in: bool,
    /// A path that is longer than its row is shortened among these; none: it goes over several rows.
    pub names: Option<&'a Names>,
    /// The decision whose texts these are, where all the rest follows from it: they are read once for a
    /// screen.
    pub of: Option<&'a AItem>,
}

/// The paths of a text, to tell where two would read the same once they are shortened.
#[derive(Debug, Default)]
pub struct Names {
    all: Vec<String>,
    /// Those that are never shortened.
    whole: Vec<String>,
}

impl Names {
    /// `whole`: what changed since the owner looked.
    pub fn of<'a>(texts: impl Iterator<Item = &'a str>, whole: Vec<String>) -> Names {
        Names {
            all: Names::paths(texts),
            whole,
        }
    }

    /// The paths that `texts` name.
    pub fn paths<'a>(texts: impl Iterator<Item = &'a str>) -> Vec<String> {
        let marks = [
            '(', ')', '<', '>', '"', '\'', '`', ',', ';', ':', '!', '?', '.', '[', ']',
        ];
        let words =
            texts.flat_map(|t| t.split(|c: char| c.is_whitespace() || "()<>[]".contains(c)));
        let words = words.map(|w| {
            w.trim_end_matches(marks)
                .trim_start_matches(['(', '<', '"', '\'', '`'])
        });
        let mut all: Vec<String> = (words.filter(|w| w.contains('/') && !w.contains("://")))
            .map(str::to_owned)
            .collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// The first folder of `path` with what stands before it, the folders between, and its name.
    fn parts(path: &str) -> Option<(&str, Vec<&str>, &str)> {
        let rooted = path.strip_prefix("~/").or(path.strip_prefix('/'));
        let from = path.len() - rooted.unwrap_or(path).len();
        let first = from + path[from..].find('/')?;
        let name = path.trim_end_matches('/').rfind('/')?;
        let between = path.get(first + 1..name)?;
        Some((
            &path[..first],
            between.split('/').collect(),
            &path[name + 1..],
        ))
    }

    /// `path` in `room` columns: some of the folders between its first one and its name give way. It
    /// stays whole where that is not enough, and where another would read the same.
    fn short(&self, path: &str, room: usize) -> String {
        let ends = |p: &str| Names::parts(p).map(|(a, _, b)| (a.to_owned(), b.to_owned()));
        let own = ends(path);
        let same = |o: &&String| o.as_str() != path && ends(o) == own;
        let Some((first, between, name)) = Names::parts(path) else {
            return path.to_owned();
        };
        if self.whole.iter().any(|w| w == path) || self.all.iter().any(|o| same(&o)) {
            return path.to_owned();
        }
        let ways = (1..=between.len()).map(|n| {
            let kept = between[n..].iter().map(|f| format!("{f}/"));
            format!("{first}/…/{}{name}", kept.collect::<String>())
        });
        let mut ways = ways.filter(|w| w.width() <= room);
        ways.next().unwrap_or_else(|| path.to_owned())
    }
}

impl Linker<'_> {
    /// [`Linker::words`] for rows of `room` columns: a path that is longer than one gives way in its
    /// middle. Its link still opens it.
    pub fn fitted(&self, text: &str, room: usize) -> Vec<Word> {
        let mut words = self.words(text);
        let Some(names) = self.names else {
            return words;
        };
        for w in &mut words {
            let long = w
                .iter()
                .map(Piece::width)
                .sum::<usize>()
                .saturating_sub(room);
            if long == 0 {
                continue;
            }
            let path = |p: &&mut Piece| p.text.contains('/') && !p.text.contains("://");
            if let Some(p) = w.iter_mut().filter(path).max_by_key(|p| p.width()) {
                p.text = names.short(&p.text, p.width().saturating_sub(long));
            }
        }
        words
    }

    /// `text` as [`Linker::words`] has it, without its links.
    pub fn shown(&self, text: &str) -> String {
        let words = self.words(text).into_iter();
        let words = words.map(|w| w.into_iter().map(|p| p.text).collect::<String>());
        words.collect::<Vec<_>>().join(" ")
    }

    /// `text` (one line of it: line breaks count as spaces) as words: markdown links become
    /// their labels, linked to their address where it may be opened; bare web addresses, file
    /// paths and the session's PR numbers are linked.
    pub fn words(&self, text: &str) -> Vec<Word> {
        let read = || match self.names {
            // A command keeps what it names.
            Some(_) => {
                let text = &commands(text);
                self.linked(text, segments(text))
            }
            None => self.linked(text, segments(text)),
        };
        match self.of {
            Some(i) => once::of_item("words", i, (self.names.is_some(), text), read),
            None => read(),
        }
    }

    /// The same for text without markdown, such as code: what looks like a link stays as it is.
    pub fn as_written(&self, text: &str) -> Vec<Word> {
        self.linked(text, vec![(text.to_owned(), None)])
    }

    fn linked(&self, text: &str, segments: Vec<(String, Option<String>)>) -> Vec<Word> {
        let own = self.own_numbers(text);
        let mut words: Vec<Word> = Vec::new();
        let mut cur: Word = Vec::new();
        // Whether `cur` holds only text outside any markdown link (it is then looked at for
        // bare addresses as a whole).
        let mut bare = true;
        let flush = |cur: &mut Word, bare: &mut bool, words: &mut Vec<Word>| {
            if cur.is_empty() {
                return;
            }
            let word = std::mem::take(cur);
            if *bare {
                let text: String = word.iter().map(|p| p.text.as_str()).collect();
                words.push(self.bare(&text, &own));
            } else {
                words.push(word);
            }
            *bare = true;
        };
        let add = |cur: &mut Word, text: &str, to: Option<&To>| match cur.last_mut() {
            Some(last) if last.to.as_ref() == to => last.text.push_str(text),
            _ => cur.push(Piece {
                text: text.to_owned(),
                to: to.cloned(),
            }),
        };
        for (seg, link) in segments {
            let to = link.as_ref().and_then(|addr| self.address(addr));
            let shown = match (&to, &link) {
                // A label that looks like an address of its own shows where it really goes.
                (Some((_, real)), Some(_)) if misleads(&seg, real) => real.clone(),
                _ => seg,
            };
            // A `file://` address is never shown as it is, only the path it names.
            let shown = no_file_scheme(&shown);
            let to = to.map(|(to, _)| to);
            for (n, part) in shown.split(char::is_whitespace).enumerate() {
                if n > 0 {
                    flush(&mut cur, &mut bare, &mut words);
                }
                let part: String = part.chars().filter(|c| !c.is_control()).collect();
                if part.is_empty() {
                    continue;
                }
                if link.is_some() {
                    bare = false;
                }
                add(&mut cur, &part, to.as_ref());
            }
        }
        flush(&mut cur, &mut bare, &mut words);
        words
    }

    /// The numbers written bare in `text` (`#12`) that are its repository's.
    fn own_numbers(&self, text: &str) -> Vec<u64> {
        if !text.contains('#') {
            return Vec::new();
        }
        let prs = self.prs.iter().filter_map(|p| Numbered::at(&p.url));
        let looks = self.looks.iter().filter_map(|l| Numbered::at(&l.target));
        let known: Vec<Numbered> = prs.chain(looks).collect();
        // A session in no repository's folder may still have pull requests in one.
        let repo = match (self.repo, known.first()) {
            ("", Some(k)) => k.of.clone(),
            (repo, _) => repo.to_owned(),
        };
        let own = |k: &&Numbered| k.of.eq_ignore_ascii_case(&repo);
        let known: Vec<u64> = known.iter().filter(own).map(|k| k.n).collect();
        let all = looks::numbered(text, &repo, &known, false);
        all.iter().filter(own).map(|k| k.n).collect()
    }

    /// A markdown link's address, opened from the view: a plain web link as it is, a file
    /// through the session's target; with what it names (the address, or the file's path).
    fn address(&self, addr: &str) -> Option<(To, String)> {
        let addr = addr.trim();
        if addr.starts_with("http://") || addr.starts_with("https://") {
            let url = looks::as_opened(addr);
            return safe_url(addr).then(|| {
                (
                    To {
                        url: url.clone(),
                        fg: None,
                    },
                    url,
                )
            });
        }
        let (url, path) = links::address(addr, self.target?)?;
        let (url, path) = self.in_worktree(addr, &url).unwrap_or((url, path));
        Some((To { url, fg: None }, path))
    }

    /// Where the file that was `written` with a path from the session's folder is really, when `url` has it
    /// in the checkout and the session works in a worktree of that: its agent found that file there, or
    /// others and none in the checkout.
    fn in_worktree(&self, written: &str, url: &str) -> Option<(String, String)> {
        let target = self.target?;
        if self.asked_in || written.starts_with(['/', '~']) || written.starts_with("file:") {
            return None;
        }
        let folder = target.cwd.trim_end_matches('/');
        let named = format!("{}/", looks::from_home(folder, folder));
        // `url`, which is that of the file `rel` in the checkout, as that of `path`.
        let as_file = |rel: &str, path: &str| {
            let there = target.url(format!("{folder}/{rel}").as_bytes(), None)?;
            // Only which line of it.
            let line = url.strip_prefix(&there)?;
            let is = line.is_empty() || line.starts_with("?line=");
            let found = target.url(path.as_bytes(), None)?;
            is.then(|| (found + line, path.to_owned()))
        };
        // The files of the session's own folder, each with the worktree it is in.
        let own = self.looks.iter().filter_map(|l| {
            let gone = l.wont.as_deref() == Some("gone");
            let here = looks::in_checkout(&l.target);
            let rel = here.as_deref().unwrap_or(&l.target);
            let rel = rel.strip_prefix(&named)?.to_owned();
            let tree = l.target.strip_suffix(&rel).filter(|_| here.is_some());
            Some((l, gone, tree, rel))
        });
        let mut trees = Vec::new();
        for (l, gone, tree, rel) in own {
            if let Some(is) = as_file(&rel, &l.target) {
                return (!gone && tree.is_some()).then_some(is);
            }
            trees.extend((!gone).then_some(tree));
        }
        let tree = trees.first().copied().flatten()?;
        let one = trees.iter().all(|t| *t == Some(tree));
        let (written, _) = written.rsplit_once(':').unwrap_or((written, ""));
        let rel = written.trim_start_matches("./");
        as_file(rel, &format!("{tree}{rel}")).filter(|_| one)
    }

    /// A word outside any markdown link: a web address, one of the session's PR numbers, or
    /// the file paths it holds, linked; the rest plain.
    fn bare(&self, word: &str, own: &[u64]) -> Word {
        // A `file://` address shows as the path it names (and links as that path).
        let word = &no_file_scheme(word);
        let lead_len = word
            .char_indices()
            .find(|(_, c)| !matches!(c, '(' | '<' | '"' | '\'' | '`'))
            .map_or(word.len(), |(i, _)| i);
        let (lead, rest) = word.split_at(lead_len);
        let core_len = rest
            .trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '>', '"', '\'', '`'])
            .len();
        let (core, tail) = rest.split_at(core_len);
        let around = |linked: Piece| -> Word {
            let mut w = Vec::new();
            if !lead.is_empty() {
                w.push(Piece::plain(lead));
            }
            w.push(linked);
            if !tail.is_empty() {
                w.push(Piece::plain(tail));
            }
            w
        };
        if (core.starts_with("https://") || core.starts_with("http://")) && safe_url(core) {
            let url = looks::as_opened(core);
            return around(Piece {
                text: url.clone(),
                to: Some(To { url, fg: None }),
            });
        }
        let number = core.strip_prefix('#').and_then(|n| n.parse::<u64>().ok());
        if let Some(n) = number.filter(|n| own.contains(n)) {
            if let Some(p) = self.prs.iter().find(|p| p.number == n && safe_url(&p.url)) {
                return around(Piece {
                    text: core.to_owned(),
                    to: Some(To {
                        url: p.url.clone(),
                        fg: Some(tone_color(super::super::model::pr_tone(p))),
                    }),
                });
            }
        }
        let found = looks::number_at(core, self.repo);
        // A bare one may be another project's, or no issue at all.
        let found = found.filter(|(f, _)| !core.starts_with('#') || own.contains(&f.n));
        if let Some((found, len)) = found {
            let mut w = around(Piece {
                text: core[..len].to_owned(),
                to: Some(To {
                    url: found.url(),
                    fg: None,
                }),
            });
            if len < core.len() {
                let at = w.len() - usize::from(!tail.is_empty());
                w.insert(at, Piece::plain(&core[len..]));
            }
            return w;
        }
        // A folder has nothing but its place to be known by.
        if self.names.is_some()
            && links::starts_abs(core.as_bytes())
            && links::refs(core, &Target::local("/")).is_empty()
        {
            let to = self.address(core).map(|(to, _)| to);
            let text = core.to_owned();
            return around(Piece { text, to });
        }
        let found = self.target.map_or(Vec::new(), |t| links::refs(word, t));
        let there = |(n, l, url): (usize, usize, String)| {
            let is = self.in_worktree(&word[n..n + l], &url);
            (n, l, Some(is.map_or(url, |(url, _)| url)))
        };
        let mut found: Vec<_> = found.into_iter().map(there).collect();
        // One is shortened also where nothing opens it.
        if self.names.is_some() {
            for (start, len, _) in links::refs(word, &Target::local("/")) {
                if !found.iter().any(|(at, ..)| *at == start) {
                    found.push((start, len, None));
                }
            }
            found.sort_unstable_by_key(|(at, ..)| *at);
        }
        let mut out = Vec::new();
        let mut at = 0;
        for (start, len, url) in found {
            if start > at {
                out.push(Piece::plain(&word[at..start]));
            }
            out.push(Piece {
                text: word[start..start + len].to_owned(),
                to: url.map(|url| To { url, fg: None }),
            });
            at = start + len;
        }
        if at < word.len() {
            out.push(Piece::plain(&word[at..]));
        }
        out
    }
}

/// `text` cut into runs outside and inside markdown links (`[label](address)`): each run's text
/// and, for a link's label, its address. None is in code, nor is "f[0](1)" one.
pub fn segments(text: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    // What of the text is code, a line at a time.
    let mut code: Vec<Range<usize>> = Vec::new();
    let mut begins = 0;
    for line in text.split_inclusive('\n') {
        let spans = code_spans(line).into_iter();
        code.extend(spans.map(|r| begins + r.start..begins + r.end));
        begins += line.len();
    }
    let mut code = code.into_iter().peekable();
    while let Some(open) = rest.find('[') {
        let at = text.len() - rest.len() + open;
        while code.next_if(|r| r.end <= at).is_some() {}
        let in_code = code.peek().is_some_and(|r| r.contains(&at));
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let in_word = text[..at].ends_with(word);
        let after = &rest[open + 1..];
        let found = after.find(']').filter(|_| !in_code).and_then(|close| {
            let label = &after[..close];
            let tail = after[close + 1..].strip_prefix('(')?;
            // One level of parentheses inside the address.
            let mut depth = 0usize;
            let end = tail.char_indices().find_map(|(i, c)| match c {
                '(' => {
                    depth += 1;
                    None
                }
                ')' if depth == 0 => Some(i),
                ')' => {
                    depth -= 1;
                    None
                }
                _ => None,
            })?;
            let addr = tail[..end].trim();
            // `<address>` and a `"title"` after it, as markdown allows.
            let addr = addr.split(" \"").next().unwrap_or(addr).trim();
            let addr = addr
                .strip_prefix('<')
                .and_then(|a| a.strip_suffix('>'))
                .unwrap_or(addr);
            let call = in_word && !addr.contains('/');
            let fine = !label.contains('[') && !addr.contains(char::is_whitespace);
            (fine && !call && !addr.is_empty()).then(|| {
                let used = open + 1 + close + 1 + 1 + end + 1;
                (label.to_owned(), addr.to_owned(), used)
            })
        });
        match found {
            Some((label, addr, used)) => {
                plain.push_str(&rest[..open]);
                if !plain.is_empty() {
                    out.push((std::mem::take(&mut plain), None));
                }
                out.push((label, Some(addr)));
                rest = &rest[used..];
            }
            None => {
                plain.push_str(&rest[..open + 1]);
                rest = &rest[open + 1..];
            }
        }
    }
    plain.push_str(rest);
    if !plain.is_empty() {
        out.push((plain, None));
    }
    out
}

/// Whether a link's label reads as an address of its own.
fn looks_like_address(label: &str) -> bool {
    let l = label.trim();
    l.contains("://") || l.starts_with('/') || l.starts_with("~/") || l.starts_with("www.")
}

/// Whether a link's label would mislead about where it goes (`real`, the address or the path
/// it names): it reads as an address that isn't that one. A label like a host and path
/// (`github.com/o/r/pull/9`) on a web link counts unless the link goes there.
fn misleads(label: &str, real: &str) -> bool {
    let l = label.trim();
    if l == real {
        return false;
    }
    if looks_like_address(l) {
        return true;
    }
    let web = real.starts_with("https://") || real.starts_with("http://");
    if !(web && looks_like_host(l)) {
        return false;
    }
    let bare = |s: &str| {
        let s = s.split_once("://").map_or(s, |(_, r)| r);
        s.strip_prefix("www.").unwrap_or(s).to_ascii_lowercase()
    };
    let (l, real) = (bare(l), bare(real));
    let goes_there = real.strip_prefix(&l).is_some_and(|rest| {
        rest.is_empty() || l.ends_with('/') || rest.starts_with(['/', '?', '#'])
    });
    !goes_there
}

/// Whether `label` reads as a host, perhaps with a path: `github.com/o/r`, `bank.example`. Any
/// dotted name is one unless it ends in a file's extension: a file name (`main.rs`,
/// `README.md`, `Cargo.toml`) is not.
fn looks_like_host(label: &str) -> bool {
    /// Extensions a file name ends in, that a host never has.
    const FILE_EXTS: &[&str] = &[
        "rs",
        "md",
        "toml",
        "json",
        "yaml",
        "yml",
        "txt",
        "lock",
        "py",
        "js",
        "ts",
        "tsx",
        "jsx",
        "mjs",
        "cjs",
        "kt",
        "kts",
        "java",
        "swift",
        "go",
        "rb",
        "sh",
        "bash",
        "zsh",
        "fish",
        "html",
        "htm",
        "css",
        "scss",
        "png",
        "jpg",
        "jpeg",
        "gif",
        "svg",
        "webp",
        "pdf",
        "csv",
        "tsv",
        "log",
        "sql",
        "xml",
        "c",
        "h",
        "cc",
        "cpp",
        "hpp",
        "m",
        "mm",
        "gradle",
        "lua",
        "zig",
        "ex",
        "exs",
        "dart",
        "vue",
        "env",
        "cfg",
        "ini",
        "conf",
        "lockb",
        "patch",
        "diff",
        "tar",
        "gz",
        "tgz",
        "zip",
        "wasm",
        "proto",
        "graphql",
        "ipynb",
        "rst",
        "adoc",
        "plist",
        "pem",
        "crt",
        "key",
        "pub",
        "bak",
        "tmp",
        "dockerfile",
        "mk",
        "cmake",
        "nix",
        "tf",
    ];
    if label.is_empty() || label.contains(char::is_whitespace) {
        return false;
    }
    let host = label.split('/').next().unwrap_or("");
    let parts: Vec<&str> = host.split('.').collect();
    let tld = parts
        .last()
        .map(|t| t.to_ascii_lowercase())
        .unwrap_or_default();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && !FILE_EXTS.contains(&tld.as_str())
}

/// `text` with every `file://` address as the path it names: `file:///a/b` and
/// `file://host/a/b` read `/a/b`.
fn no_file_scheme(text: &str) -> String {
    const SCHEME: &str = "file://";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.to_ascii_lowercase().find(SCHEME) {
        out.push_str(&rest[..at]);
        let after = &rest[at + SCHEME.len()..];
        // The host, if any, up to the path.
        let path_at = after
            .find(|c: char| c == '/' || c.is_whitespace())
            .unwrap_or(after.len());
        rest = &after[path_at..];
    }
    out.push_str(rest);
    out
}

/// `text` with its markdown links as their labels, for reading (a sentence of it in a brief).
pub fn plain_text(text: &str) -> String {
    segments(text).into_iter().map(|(t, _)| t).collect()
}

/// `words` broken into lines of at most `width` columns at spaces (a longer word is cut); a
/// space between two words of the same link belongs to it. With `max`, at most that many lines,
/// the last ending in `…` when there was more.
pub fn wrap(words: &[Word], width: usize, max: Option<usize>) -> Vec<Vec<Piece>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<Piece>> = Vec::new();
    let mut line: Vec<Piece> = Vec::new();
    let mut used = 0usize;
    let push_word = |line: &mut Vec<Piece>, used: &mut usize, word: &Word| {
        if !line.is_empty() {
            let same = line
                .last()
                .and_then(|p| p.to.as_ref())
                .is_some_and(|to| word.first().and_then(|p| p.to.as_ref()) == Some(to));
            match line.last_mut() {
                Some(last) if same || last.to.is_none() => last.text.push(' '),
                _ => line.push(Piece::plain(" ")),
            }
            *used += 1;
        }
        for p in word {
            match line.last_mut() {
                Some(last) if last.to == p.to => last.text.push_str(&p.text),
                _ => line.push(p.clone()),
            }
            *used += p.width();
        }
    };
    for word in words {
        let w: usize = word.iter().map(Piece::width).sum();
        if w > width {
            // Cut into rows of `width`, each piece keeping its link.
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            let mut row: Vec<Piece> = Vec::new();
            let mut row_used = 0;
            for p in word {
                for c in p.text.chars() {
                    let cw = c.width().unwrap_or(0);
                    if row_used + cw > width && !row.is_empty() {
                        lines.push(std::mem::take(&mut row));
                        row_used = 0;
                    }
                    match row.last_mut() {
                        Some(last) if last.to == p.to => last.text.push(c),
                        _ => row.push(Piece {
                            text: c.to_string(),
                            to: p.to.clone(),
                        }),
                    }
                    row_used += cw;
                }
            }
            line = row;
            used = row_used;
            continue;
        }
        if !line.is_empty() && used + 1 + w > width {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        push_word(&mut line, &mut used, word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    if let Some(max) = max {
        if lines.len() > max {
            lines.truncate(max.max(1));
            let last = lines.last_mut().expect("at least one line");
            let mut room = width.saturating_sub(1);
            let mut kept: Vec<Piece> = Vec::new();
            // Whether the cut fell inside a word.
            let mut in_word: Option<bool> = None;
            for p in last.drain(..) {
                if room == 0 {
                    in_word.get_or_insert(!p.text.starts_with(' '));
                    break;
                }
                let mut text = String::new();
                for c in p.text.chars() {
                    let cw = c.width().unwrap_or(0);
                    if cw > room {
                        room = 0;
                        in_word = Some(c != ' ');
                        break;
                    }
                    room -= cw;
                    text.push(c);
                }
                kept.push(Piece { text, to: p.to });
            }
            // Back to the end of the last whole word, when there is one.
            if in_word == Some(true) {
                if let Some(at) = kept.iter().rposition(|p| p.text.contains(' ')) {
                    kept.truncate(at + 1);
                    let text = &mut kept[at].text;
                    text.truncate(text.rfind(' ').unwrap_or(0));
                }
            }
            // No dangling space or full stop before the mark.
            if let Some(p) = kept.last_mut() {
                let t = p
                    .text
                    .trim_end_matches([' ', ',', ';', ':', '.', '…'])
                    .to_owned();
                p.text = t;
            }
            kept.retain(|p| !p.text.is_empty());
            kept.push(Piece::plain("…"));
            *last = kept;
        }
    }
    lines
}

/// A link on the card: where it is drawn among the card's lines.
#[derive(Clone, Debug, PartialEq)]
pub struct CardLink {
    pub line: usize,
    pub col: usize,
    pub text: String,
    pub url: String,
    pub fg: Option<Color>,
    pub bold: bool,
}

/// That `n` steps are under what is in sight.
pub fn steps_more(n: usize) -> String {
    format!("↓ {n} more step{}", if n == 1 { "" } else { "s" })
}

/// What of a decision a line is, for whether that was on screen: it goes with the line, wherever that is
/// drawn. Each has the count of the rows of its kind before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Row {
    /// Of what is to be read before an answer goes.
    Read(usize),
    /// Of what is picked and written.
    Must(usize),
    /// Of what `enter` does.
    Does(usize),
    /// Beside the answers together: row `at` of the `of` rows that question `n` has, all of which are there.
    Asks { n: usize, at: usize, of: usize },
    /// The line of that place, for where a screen has it.
    Line(usize),
}

/// A span without a character, which draws nothing, has it in a colour that is not seen either.
const ROW: std::ops::Range<u8> = 0xA0..0xA5;

/// Say what `line` is.
pub fn note_row(line: &mut Line, is: Row) {
    let (kind, n) = match is {
        Row::Read(n) => (0, n),
        Row::Must(n) => (1, n),
        Row::Does(n) => (2, n),
        // No more than `ASK_MOST` rows.
        Row::Asks { n, at, of } => (3, (n << 4) | ((at & 3) << 2) | (of & 3)),
        Row::Line(n) => (4, n),
    };
    let n = u16::try_from(n).unwrap_or(u16::MAX).to_be_bytes();
    let colour = Color::Rgb(ROW.start + kind, n[0], n[1]);
    let style = Style::new().underline_color(colour);
    line.spans.push(Span::styled("", style));
}

/// What `line` is.
pub fn rows_noted<'a>(line: &'a Line) -> impl Iterator<Item = Row> + 'a {
    let spans = line.spans.iter().filter(|s| s.content.is_empty());
    spans.filter_map(|s| {
        let Some(Color::Rgb(kind, a, b)) = s.style.underline_color else {
            return None;
        };
        let n = usize::from(u16::from_be_bytes([a, b]));
        let kind = ROW.contains(&kind).then(|| kind - ROW.start)?;
        Some(match kind {
            0 => Row::Read(n),
            1 => Row::Must(n),
            2 => Row::Does(n),
            3 => Row::Asks {
                n: n >> 4,
                at: (n >> 2) & 3,
                of: n & 3,
            },
            _ => Row::Line(n),
        })
    })
}

/// The lines of a step of a job, from `step` to `end`, with what stands right before it and right after it,
/// which may turn it around: it is never shown without them at the end of a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Together {
    pub from: usize,
    pub step: usize,
    pub end: usize,
}

/// The card's lines and the links on them.
#[derive(Clone, Debug, Default)]
pub struct CardLines {
    pub lines: Vec<Line<'static>>,
    pub links: Vec<CardLink>,
    /// The lines of the question the keys answer now, on a decision that asks several.
    pub keep: Option<(usize, usize)>,
    /// The lines of each answer: none is broken off at the end of a screen.
    pub whole: Vec<(usize, usize)>,
    /// The lines that stay on screen under the rest, however long that is; what sending does, and
    /// "Send anyway?", are the last.
    pub pinned: Vec<(usize, usize)>,
    /// The lines of the question that is answered: with the title, over the rest.
    pub head: Option<(usize, usize)>,
    /// They are only the end of a long question: over the rest once that is scrolled past them.
    pub head_ends: bool,
    /// The lines of the question and of what follows it.
    pub asked: Option<(usize, usize)>,
    /// How many rows there are to be read before an answer goes, with those that are not here.
    pub reads: usize,
    /// How many rows it has of what its question is about.
    pub about: usize,
    /// The first line of each step of a job.
    pub steps: Vec<usize>,
    /// The steps with what is beside each.
    pub together: Vec<Together>,
    /// Where the card opens when it is longer than the screen.
    pub start: Option<usize>,
    /// What the card is about, and the line that says so, for where that is scrolled off.
    pub title: Option<(usize, String)>,
    /// What has to be in sight for an answer to go: what is picked and written.
    pub must: Vec<(usize, usize)>,
    /// Where the cursor is (line, column), in what is being typed.
    pub cursor: Option<(usize, usize)>,
}

impl Together {
    fn moved(self, by: impl Fn(usize) -> usize) -> Together {
        Together {
            from: by(self.from),
            step: by(self.step),
            end: by(self.end),
        }
    }
}

impl CardLines {
    /// Where the lines `from..to` of a screen end, so that no step is there without what follows it: the
    /// last ones go before that does. All of them, where the first one is too long for any screen.
    fn whole_steps(&self, from: usize, to: usize) -> usize {
        let mut end = to;
        for t in self.together.iter().rev() {
            if (from..end).contains(&t.step) && t.end > end {
                // What is before it may be what is after the last one.
                let last = self.together.iter().filter(|o| o.step < t.step);
                let last = last.map(|o| o.end.min(t.step)).max();
                end = last.map_or(t.from, |l| l.max(t.from));
            }
        }
        let first = self.together.iter().find(|t| (from..to).contains(&t.step));
        let long = first.is_some_and(|t| t.step >= end && t.end - t.from > to - from);
        if long {
            to
        } else {
            end
        }
    }

    /// The same card with nothing on its lines but their place, to try it on a screen.
    pub fn bare(&self) -> CardLines {
        let line = |n| {
            let mut l = Line::default();
            note_row(&mut l, Row::Line(n));
            l
        };
        CardLines {
            lines: (0..self.lines.len()).map(line).collect(),
            whole: self.whole.clone(),
            pinned: self.pinned.clone(),
            head: self.head,
            head_ends: self.head_ends,
            cursor: self.cursor,
            steps: self.steps.clone(),
            together: self.together.clone(),
            start: self.start,
            ..CardLines::default()
        }
    }

    /// Clear the steps at the end of the lines `from..to` of a screen that have no room there for what
    /// follows them. The first line that is not in sight for it.
    pub fn cut_steps(&mut self, from: usize, to: usize) -> usize {
        let to = to.min(self.lines.len());
        let end = self.whole_steps(from, to);
        for l in self.lines.iter_mut().take(to).skip(end) {
            *l = Line::raw("");
        }
        self.links.retain(|l| !(end..to).contains(&l.line));
        end
    }

    /// How far to go on from the lines `from..to` of a screen, so that no step is passed over, and the next
    /// one is there with what is before it.
    pub fn page_on(&self, from: usize, to: usize) -> usize {
        let end = self.whole_steps(from, to);
        let next = self.together.iter().filter(|t| t.step >= end);
        let next = next.map(|t| t.from).min().filter(|l| *l > from);
        next.map_or(end, |l| l.min(end)).max(from + 1) - from
    }

    pub fn push(&mut self, mut line: Line<'static>) {
        for s in line.spans.iter_mut().filter(|s| is_coded(&s.content)) {
            s.content = as_written(&s.content).into();
        }
        self.lines.push(line);
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// `more` under what is here, with its links.
    pub fn append(&mut self, more: CardLines) {
        let at = self.lines.len();
        self.lines.extend(more.lines);
        if let Some((line, col)) = more.cursor {
            self.cursor = Some((line + at, col));
        }
        let whole = more.whole.into_iter();
        self.whole.extend(whole.map(|(a, b)| (a + at, b + at)));
        self.steps.extend(more.steps.into_iter().map(|l| l + at));
        let of = more.together.into_iter();
        self.together.extend(of.map(|t| t.moved(|l| l + at)));
        self.start = self.start.or(more.start.map(|l| l + at));
        self.links.extend(more.links.into_iter().map(|mut l| {
            l.line += at;
            l
        }));
    }

    /// Take the title (the first line) and the pinned lines out, for a screen of `rows`. One too
    /// small for them has the last of those alone.
    pub fn unpin(&mut self, rows: usize) -> (Option<CardLines>, CardLines) {
        // The rows that say how much is cut, and some of the text.
        const REST: usize = 4;
        let mut pins = std::mem::take(&mut self.pinned);
        let Some(yn) = pins.last().copied() else {
            return (None, CardLines::default());
        };
        let of = |pins: &[(usize, usize)]| pins.iter().map(|(a, b)| b - a).sum::<usize>();
        // The question goes before some of the text does.
        let asked = self.head.take().map_or(0..0, |(from, end)| from..end);
        if !asked.is_empty() && 1 + asked.len() + of(&pins) + REST <= rows {
            return self.unpin_asked(pins, asked);
        }
        if 1 + of(&pins) + REST > rows {
            pins = vec![yn];
        }
        let titled = 1 + of(&pins) + REST <= rows;
        let out = self.take_pins(pins);
        let title = titled.then(|| {
            let (own, mut rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.links)
                .into_iter()
                .partition(|l| l.line == 0);
            rest.iter_mut().for_each(|l| l.line -= 1);
            self.links = rest;
            CardLines {
                lines: vec![self.lines.remove(0)],
                links: own,
                ..CardLines::default()
            }
        });
        let up = usize::from(titled);
        let len = self.lines.len();
        self.steps
            .iter_mut()
            .for_each(|l| *l = l.saturating_sub(up));
        for t in &mut self.together {
            *t = t.moved(|l| l.saturating_sub(up));
        }
        self.keep = (self.keep).map(|(from, end)| (from.saturating_sub(up), end.min(len)));
        (title, out)
    }

    /// The lines of `pins` with their links, taken out.
    fn take_pins(&mut self, pins: Vec<(usize, usize)>) -> CardLines {
        let mut out = CardLines::default();
        for (from, end) in pins.into_iter().rev() {
            let rows = end - from;
            out.links.iter_mut().for_each(|l| l.line += rows);
            out.lines.splice(0..0, self.lines.drain(from..end));
            for mut l in std::mem::take(&mut self.links) {
                if (from..end).contains(&l.line) {
                    l.line -= from;
                    out.links.push(l);
                } else {
                    l.line -= if l.line < from { 0 } else { rows };
                    self.links.push(l);
                }
            }
        }
        out
    }

    /// The lines `from..end` with their links.
    fn part(&self, (from, end): (usize, usize)) -> CardLines {
        let links = self.links.iter().filter(|l| (from..end).contains(&l.line));
        CardLines {
            lines: self.lines[from..end].to_vec(),
            links: (links.cloned())
                .map(|mut l| {
                    l.line -= from;
                    l
                })
                .collect(),
            ..CardLines::default()
        }
    }

    /// The same where the lines of the question, `asked`, stay under the title.
    fn unpin_asked(
        &mut self,
        pins: Vec<(usize, usize)>,
        asked: std::ops::Range<usize>,
    ) -> (Option<CardLines>, CardLines) {
        let out = self.take_pins(pins);
        let up = 1 + asked.len();
        let mut title = CardLines::default();
        title.lines.extend(self.lines.drain(asked.clone()));
        title.lines.insert(0, self.lines.remove(0));
        for mut l in std::mem::take(&mut self.links) {
            if l.line == 0 {
                title.links.push(l);
            } else if asked.contains(&l.line) {
                l.line = l.line + 1 - asked.start;
                title.links.push(l);
            } else {
                l.line -= if l.line < asked.start { 1 } else { up };
                self.links.push(l);
            }
        }
        let len = self.lines.len();
        let moved = |n: usize| n.saturating_sub(if n < asked.end { 1 } else { up });
        self.keep = (self.keep).map(|(from, end)| (moved(from).min(len), moved(end).min(len)));
        self.cursor = self.cursor.map(|(line, col)| (moved(line), col));
        self.steps.iter_mut().for_each(|l| *l = moved(*l));
        self.together.iter_mut().for_each(|t| *t = t.moved(moved));
        (Some(title), out)
    }

    /// Put the last pinned lines at the end of the screen that shows the lines `from..to`, where
    /// they are not in it, and the question above what is left: over what is there, but never over
    /// what is being typed. The first line that is not in sight for it.
    pub fn pin_at(&mut self, from: usize, to: usize) -> usize {
        let Some((a, b)) = self.pinned.last().copied() else {
            return to;
        };
        if to > self.lines.len() {
            return to;
        }
        // Before anything is drawn over them.
        let question = self.head.map(|at| self.part(at));
        let typed = self.cursor.map(|(l, _)| l);
        let mut at = a.min(to);
        if a < from || b > to {
            at = to.saturating_sub(b - a).max(from);
            if typed.is_some_and(|l| (at..to).contains(&l)) {
                return to;
            }
            self.cover(at, self.part((a, b)), to);
        }
        let ends = self.head_ends;
        let out = |(q, end): &(usize, usize)| *q < from || (*end > at && !ends);
        let Some((q, end)) = self.head.filter(out) else {
            return at;
        };
        let rows = end - q;
        let on = if q < from {
            from
        } else {
            at.saturating_sub(rows)
        };
        let covers = |l: usize| (on..on + rows).contains(&l);
        // Something else is in sight too.
        if at.saturating_sub(from) <= rows || typed.is_some_and(covers) {
            return at;
        }
        self.cover(on, question.unwrap_or_default(), at);
        if on > from {
            on
        } else {
            at
        }
    }

    /// Draw `part` over the lines from `at` on, up to `to`.
    fn cover(&mut self, at: usize, part: CardLines, to: usize) {
        let end = to.min(at + part.len());
        self.links.retain(|l| !(at..end).contains(&l.line));
        for (n, line) in (at..end).zip(part.lines) {
            self.lines[n] = line;
        }
        for mut l in part.links {
            l.line += at;
            if l.line < end {
                self.links.push(l);
            }
        }
    }

    /// Keep the title (the first line) and as many of the others as fit in `rows` with it: those to have
    /// in sight, else the first ones. For a block without links.
    pub fn shorten(&mut self, rows: usize) {
        let rest = rows.saturating_sub(1);
        if self.len() <= rows || rows == 0 {
            return;
        }
        let (from, end) = self.in_sight(rest).unwrap_or((1, 1));
        let last = (self.len() - rest).max(1);
        let from = from
            .min(end.saturating_sub(1))
            .max(end.saturating_sub(rest));
        let from = from.clamp(1, last);
        self.lines = std::mem::take(&mut self.lines)
            .into_iter()
            .enumerate()
            .filter(|(n, _)| *n == 0 || (from..from + rest).contains(n))
            .map(|(_, l)| l)
            .collect();
        self.cursor = (self.cursor)
            .filter(|(line, _)| (from..from + rest).contains(line))
            .map(|(line, col)| (line - from + 1, col));
        self.keep = None;
    }

    /// The lines to have in sight on a screen of `rows`: those of [`CardLines::keep`], but where
    /// they don't all fit the ones up to the cursor.
    pub fn in_sight(&self, rows: usize) -> Option<(usize, usize)> {
        match self.cursor {
            Some((line, _)) => {
                let (from, end) = self.keep.unwrap_or((line, line + 1));
                let fits = end.saturating_sub(from) <= rows;
                Some(if fits { (from, end) } else { (from, line + 1) })
            }
            None => self.keep,
        }
    }

    /// One line: `lead`, then `pieces` in `style`, the linked ones underlined.
    pub fn rich(&mut self, lead: Vec<Span<'static>>, pieces: Vec<Piece>, style: Style) {
        let mut col: usize = lead.iter().map(Span::width).sum();
        let mut spans = lead;
        for mut p in pieces {
            if is_coded(&p.text) {
                p.text = as_written(&p.text);
            }
            let w = p.width();
            match p.to {
                Some(to) => {
                    let mut s = style.add_modifier(Modifier::UNDERLINED);
                    if let Some(fg) = to.fg {
                        s = s.fg(fg);
                    }
                    self.links.push(CardLink {
                        line: self.lines.len(),
                        col,
                        text: p.text.clone(),
                        url: to.url,
                        fg: s.fg,
                        bold: s.add_modifier.contains(Modifier::BOLD),
                    });
                    spans.push(Span::styled(p.text, s));
                }
                None => spans.push(Span::styled(p.text, style)),
            }
            col += w;
        }
        self.lines.push(Line::from(spans));
    }

    /// The links from line `from` on in the colour of the text, only underlined.
    pub fn plain_links(&mut self, from: usize) {
        for l in self.lines.iter_mut().skip(from) {
            for s in &mut l.spans {
                if s.style.add_modifier.contains(Modifier::UNDERLINED) {
                    s.style.fg = None;
                }
            }
        }
        for l in self.links.iter_mut().filter(|l| l.line >= from) {
            l.fg = None;
        }
    }

    /// `right` at the right of the last line, ending at column `end` (at least two spaces
    /// after what is there).
    pub fn right_align(&mut self, right: Vec<Span<'static>>, end: usize) {
        let Some(last) = self.lines.last_mut() else {
            return;
        };
        let rw: usize = right.iter().map(Span::width).sum();
        let used = last.width();
        last.spans
            .push(Span::raw(" ".repeat(end.saturating_sub(used + rw).max(2))));
        last.spans.extend(right);
    }

    /// [`CardLines::wrapped`] with `right` at the right of its first line, ending at column
    /// `end` (`(width, end)`); the text wraps short of it.
    #[allow(clippy::too_many_arguments)]
    pub fn wrapped_right(
        &mut self,
        first: Vec<Span<'static>>,
        next: Vec<Span<'static>>,
        text: &str,
        linker: Linker,
        (width, end): (usize, usize),
        right: Vec<Span<'static>>,
        style: Style,
    ) {
        let rw: usize = right.iter().map(Span::width).sum();
        let w = if rw > 0 {
            width.saturating_sub(rw + 2).max(8)
        } else {
            width
        };
        let words = linker.words(text);
        for (n, l) in wrap(&words, w, None).into_iter().enumerate() {
            let lead = if n == 0 { first.clone() } else { next.clone() };
            self.rich(lead, l, style);
            if n == 0 && rw > 0 {
                self.right_align(right.clone(), end);
            }
        }
    }

    /// `text` wrapped at `width`, its first line after `first` and the others after `next`
    /// (at most `max` lines).
    #[allow(clippy::too_many_arguments)]
    pub fn wrapped(
        &mut self,
        first: Vec<Span<'static>>,
        next: Vec<Span<'static>>,
        text: &str,
        linker: Linker,
        width: usize,
        max: Option<usize>,
        style: Style,
    ) {
        self.wrapped_words(first, next, &linker.fitted(text, width), width, max, style);
    }

    /// The same for words that are there already.
    pub fn wrapped_words(
        &mut self,
        first: Vec<Span<'static>>,
        next: Vec<Span<'static>>,
        words: &[Word],
        width: usize,
        max: Option<usize>,
        style: Style,
    ) {
        for (n, l) in wrap(words, width, max).into_iter().enumerate() {
            let lead = if n == 0 { first.clone() } else { next.clone() };
            self.rich(lead, l, style);
        }
    }
}

impl Extend<Line<'static>> for CardLines {
    fn extend<T: IntoIterator<Item = Line<'static>>>(&mut self, iter: T) {
        self.lines.extend(iter);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(line: &[Piece]) -> Vec<(String, Option<String>)> {
        line.iter()
            .map(|p| (p.text.clone(), p.to.as_ref().map(|t| t.url.clone())))
            .collect()
    }

    #[test]
    fn a_markdown_link_shows_its_label_and_hides_its_address() {
        let target = Target::local("/home/u/repo");
        let l = Linker {
            target: Some(&target),
            prs: &[],
            repo: "",
            looks: &[],
            asked_in: false,
            names: None,
            of: None,
        };
        let words = l.words(
            "see [the shot](file:///home/u/repo/a%20b.png) and [docs](https://example.com/x).",
        );
        let line = wrap(&words, 80, None).remove(0);
        let shown: String = line.iter().map(|p| p.text.as_str()).collect();
        assert_eq!(shown, "see the shot and docs.");
        let t = texts(&line);
        assert!(t.contains(&(
            "the shot".into(),
            Some("file:///home/u/repo/a%20b.png".into())
        )));
        assert!(t.contains(&("docs".into(), Some("https://example.com/x".into()))));
    }

    #[test]
    fn a_remote_sessions_file_link_goes_to_the_loopback_server() {
        let target = Target {
            base: Some("http://127.0.0.1:9/tok/m/s".into()),
            cwd: "/home/u/repo".into(),
        };
        let l = Linker {
            target: Some(&target),
            prs: &[],
            repo: "",
            looks: &[],
            asked_in: false,
            names: None,
            of: None,
        };
        let words = l.words("[shot.png](file:///home/u/repo/shot.png) and src/app.rs:12");
        let urls: Vec<String> = words
            .iter()
            .flatten()
            .filter_map(|p| p.to.as_ref().map(|t| t.url.clone()))
            .collect();
        assert_eq!(
            urls,
            [
                "http://127.0.0.1:9/tok/m/s/home/u/repo/shot.png",
                "http://127.0.0.1:9/tok/m/s/home/u/repo/src/app.rs?line=12#L12"
            ]
        );
        assert!(!words.iter().flatten().any(|p| p.text.contains("file://")));
    }

    /// A path from the session's folder is a file of the worktree it works in, where its agent found that.
    #[test]
    fn a_relative_path_opens_the_file_of_the_worktree() {
        for (root, base, before) in [
            ("/tmp/shop", None, "file://"),
            (
                "/tmp/shop",
                Some("http://127.0.0.1:9/t".to_owned()),
                "http://127.0.0.1:9/t",
            ),
            (
                "/home/u/shop",
                Some("http://127.0.0.1:9/t".to_owned()),
                "http://127.0.0.1:9/t",
            ),
        ] {
            let target = Target {
                base,
                cwd: root.into(),
            };
            let shown = looks::from_home(root, root);
            let look = |path: &str, wont: Option<&str>| Look {
                target: format!("{shown}/.claude/worktrees/badges/{path}"),
                wont: wont.map(str::to_owned),
                ..Look::default()
            };
            let looks = [
                look("docs/one.svg", None),
                look("docs/gone.svg", Some("gone")),
            ];
            let l = Linker {
                target: Some(&target),
                looks: &looks,
                ..Linker::default()
            };
            let to = |text: &str| -> String {
                let words = l.words(text);
                let mut all = words.iter().flatten().filter_map(|p| p.to.as_ref());
                all.next()
                    .unwrap_or_else(|| panic!("{text} {root}"))
                    .url
                    .clone()
            };
            let tree = format!(
                "{}.claude/worktrees/badges/docs/one.svg",
                match shown.as_str() {
                    "/tmp/shop" => format!("{before}/tmp/shop/"),
                    _ => format!("{before}/~/shop/"),
                }
            );
            assert_eq!(to("see docs/one.svg."), tree);
            assert_eq!(to("[the badge](docs/one.svg)"), tree);
            assert_eq!(
                to("docs/one.svg:3"),
                format!(
                    "{tree}{}",
                    match before {
                        "file://" => "",
                        _ => "?line=3#L3",
                    }
                )
            );
            // Nobody looked for this one, but it is where the others are.
            let other = tree.replace("one.svg", "two.md");
            assert_eq!(to("docs/two.md"), other);
            assert_eq!(to("[it](./docs/two.md)"), other);
            // One that isn't there, and one that is written whole, are what they say.
            let gone = "docs/gone.svg";
            assert_eq!(to(gone), format!("{before}{root}/{gone}"));
            let whole = format!("{root}/docs/one.svg");
            assert_eq!(to(&whole), format!("{before}{whole}"));
            // With a file of the checkout among them nobody knows.
            let mut mixed = looks.to_vec();
            mixed.push(Look {
                target: format!("{shown}/docs/three.md"),
                ..Look::default()
            });
            let l = Linker { looks: &mixed, ..l };
            let words = l.words("docs/two.md");
            let url = words.iter().flatten().find_map(|p| p.to.as_ref());
            assert_eq!(url.unwrap().url, format!("{before}{root}/docs/two.md"));
        }
    }

    #[test]
    fn without_a_target_files_stay_plain_and_other_schemes_show_only_the_label() {
        let l = Linker::default();
        let words = l
            .words("[shot](file:///x/y.png) [mail](mailto:a@example.com) [x](javascript:alert(1))");
        let line = wrap(&words, 80, None).remove(0);
        assert_eq!(texts(&line), [("shot mail x".to_owned(), None::<String>)]);
    }

    #[test]
    fn a_label_that_pretends_to_be_another_address_shows_the_real_one() {
        let l = Linker::default();
        let words = l.words("[https://good.example](https://evil.example/x)");
        let shown: String = words.iter().flatten().map(|p| p.text.as_str()).collect();
        assert_eq!(shown, "https://evil.example/x");
    }

    #[test]
    fn a_label_like_a_host_shows_the_real_address_unless_it_goes_there() {
        let l = Linker::default();
        let shown = |text: &str| -> String {
            wrap(&l.words(text), 80, None)
                .remove(0)
                .iter()
                .map(|p| p.text.as_str())
                .collect()
        };
        assert_eq!(
            shown("[github.com/o/r/pull/9](https://evil.example)"),
            "https://evil.example"
        );
        assert_eq!(
            shown("[github.com](https://github.com.evil.example/)"),
            "https://github.com.evil.example/"
        );
        // Where it goes: the label stays.
        assert_eq!(
            shown("[github.com/o/r/pull/9](https://github.com/o/r/pull/9)"),
            "github.com/o/r/pull/9"
        );
        assert_eq!(shown("[the PR](https://evil.example)"), "the PR");
        // A file name is no host: the label shows.
        for name in ["main.rs", "README.md", "Cargo.toml"] {
            assert_eq!(
                shown(&format!(
                    "[{name}](https://github.com/o/r/blob/main/{name})"
                )),
                name
            );
        }
        assert_eq!(
            shown("[mini.lan/status](https://evil.example)"),
            "https://evil.example"
        );
        // Any dotted name that isn't a file's: a host, with or without a path.
        for host in ["bank.ru", "bank.me"] {
            assert_eq!(
                shown(&format!("[{host}](https://evil.example/login)")),
                "https://evil.example/login"
            );
        }
        assert_eq!(
            shown("[README.md](https://evil.example/readme)"),
            "README.md"
        );
    }

    #[test]
    fn a_file_address_never_shows_as_it_is() {
        // Bare, and as a label with no link target to open it; then with a target.
        let shown: String = Linker::default()
            .words("see file:///home/u/a.txt and [file:///home/u/b.txt](file:///home/u/b.txt)")
            .iter()
            .flatten()
            .map(|p| p.text.as_str())
            .collect();
        assert!(!shown.contains("file://"), "{shown}");
        assert!(shown.contains("/home/u/a.txt"), "{shown}");
        assert!(shown.contains("/home/u/b.txt"), "{shown}");
        let target = Target::local("/home/u");
        let l = Linker {
            target: Some(&target),
            prs: &[],
            repo: "",
            looks: &[],
            asked_in: false,
            names: None,
            of: None,
        };
        let words = l.words("see file:///home/u/a.txt now");
        assert!(!words.iter().flatten().any(|p| p.text.contains("file://")));
        assert_eq!(no_file_scheme("file://mini.lan/tmp/a.html"), "/tmp/a.html");
    }

    #[test]
    fn link_columns_count_wide_characters_as_two() {
        let l = Linker::default();
        let words = l.words("✅ 完了 see [the PR](https://example.com/pull/9)");
        let mut out = CardLines::default();
        out.rich(
            vec![Span::raw(" ")],
            wrap(&words, 80, None).remove(0),
            Style::new(),
        );
        let link = &out.links[0];
        assert_eq!(link.text, "the PR");
        // " " 1, "✅" 2, " " 1, "完了" 4, " see " 5.
        assert_eq!(link.col, 13);
        // Where ratatui draws it.
        let before: usize = out.lines[0]
            .spans
            .iter()
            .take_while(|s| s.content != "the PR")
            .map(Span::width)
            .sum();
        assert_eq!(before, link.col);
        // Wrapping counts them the same: 10 columns of wide characters are 5 of them.
        let words = l.words("完了完了完了完了完了完了");
        let lines = wrap(&words, 10, None);
        assert_eq!(lines[0][0].text.chars().count(), 5);
    }

    #[test]
    fn a_label_wrapping_over_two_lines_is_two_links_to_one_address() {
        let l = Linker::default();
        let words = l.words("aa [one two three](https://example.com/z) bb");
        let lines = wrap(&words, 12, None);
        let linked: Vec<(String, Option<String>)> = lines
            .iter()
            .flat_map(|l| texts(l))
            .filter(|(_, u)| u.is_some())
            .collect();
        assert_eq!(linked.len(), 2, "{lines:?}");
        assert!(linked
            .iter()
            .all(|(_, u)| u.as_deref() == Some("https://example.com/z")));
    }

    #[test]
    fn bare_urls_and_pr_numbers_link_and_keep_their_punctuation_plain() {
        let pr = PrInfo {
            number: 412,
            url: "https://github.com/o/r/pull/412".into(),
            state: "open".into(),
            ..PrInfo::default()
        };
        let prs = [pr];
        let l = Linker {
            target: None,
            prs: &prs,
            repo: "",
            looks: &[],
            asked_in: false,
            names: None,
            of: None,
        };
        let words = l.words("(see https://example.com/a), #412. #9");
        let t: Vec<_> = words.iter().flat_map(|w| texts(w)).collect();
        assert!(t.contains(&(
            "https://example.com/a".into(),
            Some("https://example.com/a".into())
        )));
        assert!(t.contains(&("),".into(), None)));
        assert!(t.contains(&(
            "#412".into(),
            Some("https://github.com/o/r/pull/412".into())
        )));
        assert!(t.contains(&("#9".into(), None)));
    }

    #[test]
    fn code_that_looks_like_a_link_stays_as_written() {
        let l = Linker::default();
        let read = |words: Vec<Word>| {
            let words = words.iter().map(|w| w.iter().map(|p| &*p.text).collect());
            words.collect::<Vec<String>>().join(" ")
        };
        for text in [
            "Run `a[b](c)` and `[b](c)`",
            "Run a[b](c) now",
            "Call run_[0](1)",
            "``x ` [b](c)``",
        ] {
            assert_eq!(read(l.words(text)), text);
        }
        for (text, want) in [
            ("[`a.rs`](https://example.com/a) and [b](c)", "`a.rs` and b"),
            ("see[the PR](https://example.com/9)", "seethe PR"),
            ("完了[地図](docs/map.md)", "完了地図"),
            // A lone mark opens no code.
            ("it's ` so\n[b](c) ` d", "it's ` so b ` d"),
        ] {
            assert_eq!(read(l.words(text)), want, "{text}");
        }
        assert_eq!(read(l.as_written("x [b](c)")), "x [b](c)");
    }

    #[test]
    fn a_host_of_another_alphabet_shows_as_it_is_looked_up() {
        let l = Linker::default();
        let real = "https://xn--pple-43d.example/a";
        let odd = "https://\u{430}pple.example/a";
        for text in [odd.to_owned(), format!("[{odd}]({odd})")] {
            let words = l.words(&text);
            assert_eq!(
                texts(&words[0]),
                [(real.into(), Some(real.into()))],
                "{text}"
            );
        }
    }

    #[test]
    fn a_cut_wrap_ends_in_an_ellipsis() {
        let l = Linker::default();
        let words = l.words("one two three four five six");
        let lines = wrap(&words, 9, Some(2));
        assert_eq!(lines.len(), 2);
        let last: String = lines[1].iter().map(|p| p.text.as_str()).collect();
        assert!(last.ends_with('…'), "{last}");
        assert!(last.chars().count() <= 9);
    }

    #[test]
    fn a_cut_wrap_ends_on_a_whole_word() {
        let l = Linker::default();
        let text = |lines: Vec<Vec<Piece>>| -> String {
            lines[0].iter().map(|p| p.text.as_str()).collect()
        };
        assert_eq!(
            text(wrap(&l.words("one two three four"), 7, Some(1))),
            "one…"
        );
        assert_eq!(
            text(wrap(&l.words("one two three four"), 8, Some(1))),
            "one two…"
        );
        assert_eq!(text(wrap(&l.words("abcdefgh ijk"), 8, Some(1))), "abcdefg…");
    }

    /// An address is always whole. A path is, too, in a row that has the room; else some of its middle
    /// gives way, and never where another would read the same or where it is new.
    #[test]
    fn a_path_gives_way_in_its_middle() {
        let text = "Is ~/shop/docs/a/b/plan.md:12 (or /tmp/x/y/new/) like \
                    https://live.shop.example/a/b/c.html?x=1#y, config/prod/a/set.toml, \
                    config/test/a/set.toml, dist/*.js, `cat ~/shop/a/b/c/d.md` and either/or?";
        let names = Names::of([text].into_iter(), vec!["art/a/b/c/new.png".into()]);
        let l = Linker {
            asked_in: false,
            names: Some(&names),
            ..Linker::default()
        };
        assert_eq!(as_written(&l.shown(text)), text);
        let at = |room: usize, word: &str| -> String {
            let words = l.fitted(text, room).into_iter();
            let mut words = words.map(|w| w.into_iter().map(|p| p.text).collect::<String>());
            as_written(&words.find(|w| w.contains(word)).unwrap())
        };
        assert_eq!(at(26, "plan"), "~/shop/docs/a/b/plan.md:12");
        assert_eq!(at(25, "plan"), "~/shop/…/a/b/plan.md:12");
        assert_eq!(at(20, "plan"), "~/shop/…/plan.md:12");
        assert_eq!(
            at(9, "plan"),
            "~/shop/docs/a/b/plan.md:12",
            "no room for its name"
        );
        assert_eq!(at(12, "/new/"), "/tmp/…/new/)");
        assert_eq!(at(9, "html"), "https://live.shop.example/a/b/c.html?x=1#y,");
        assert_eq!(at(20, "prod"), "config/prod/a/set.toml,");
        assert_eq!(at(20, "test"), "config/test/a/set.toml,");
        assert_eq!(at(9, "either"), "either/or?");
        assert_eq!(names.short("art/a/b/c/new.png", 14), "art/a/b/c/new.png");
        assert_eq!(names.short("art/a/b/c/old.png", 14), "art/…/old.png");
    }
}
