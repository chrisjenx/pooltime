//! What there is to look at in a session's text: the pictures, pages, notes and web links it links
//! to. Never read here, only named; the session's agent looks whether each opens
//! ([`crate::fleet::claude::shown`]).

use std::net::Ipv4Addr;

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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Look {
    /// What the message calls it, on one line; its file name or address where it has no words.
    pub label: String,
    /// An `https://` address, or a path on the session's machine (from `/` or `~/`).
    pub target: String,
}

impl Look {
    pub fn new(label: String, target: String) -> Look {
        Look { label, target }
    }
}

/// The file `path` of a Claude Code worktree (`<checkout>/.claude/worktrees/<name>/`) in the checkout
/// itself.
pub fn in_checkout(path: &str) -> Option<String> {
    let (root, rest) = path.split_once("/.claude/worktrees/")?;
    let (_, rel) = rest.split_once('/')?;
    (!rel.is_empty()).then(|| format!("{root}/{rel}"))
}

/// The links of `text`, in order, each target once, at most [`MAX_LOOKS`]: markdown links and
/// pictures, and addresses and paths written out. Paths from the session's folder are put after
/// `cwd`. Code blocks are not read.
pub fn looks(text: &str, cwd: &str) -> Vec<Look> {
    links_of(text, |raw, named| target(raw, cwd, named))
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

/// Whether `path` is a picture, by how it ends.
pub fn is_picture(path: &str) -> bool {
    let end = path.rsplit('.').next().unwrap_or_default();
    let end = end.to_ascii_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp", "svg"].contains(&end.as_str())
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
pub(in crate::fleet) fn unseen(c: char) -> bool {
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

/// [`Shown::from`] of an issue's address that the owner typed.
pub const TYPED: &str = "typed";

/// Whether the web address `target` is the page of the issue `id`. A branch of that name on a code
/// host is none.
fn is_page_of(target: &str, id: &str) -> bool {
    let host = host_of(target).map(|h| h.split('/').next().unwrap_or_default());
    let fine = target.starts_with("https://")
        && host.is_some_and(|h| !["github.com", "gitlab.com", "bitbucket.org"].contains(&h));
    let parts = target.split(['/', '?', '#', '=', '&']).skip(3);
    fine && parts.into_iter().any(|p| p.eq_ignore_ascii_case(id))
}

/// Whether the web address `target` is the page of an issue ([`is_page_of`]).
pub fn is_issue(target: &str) -> bool {
    let mut parts = target.split(['/', '?', '#', '=', '&']).skip(3);
    let id = |p: &str| tracker_ids(p) == [p];
    parts.any(|p| id(&p.to_ascii_uppercase()) && is_page_of(target, p))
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
                for text in [format!("See {url} now"), format!("[x]({url})")] {
                    let got = looks(&text, "/w");
                    let got: Vec<&str> = got.iter().map(|l| &*l.target).collect();
                    assert_eq!(got, [url.as_str()], "{text}");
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
    fn a_label_like_a_file_says_what_host_it_opens() {
        let got = found("[notes.md](https://evil.example/x) [run.sh](https://evil.example/y)");
        let got: Vec<_> = got.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(got, ["notes.md (evil.example)", "evil.example"]);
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

    #[test]
    fn a_trackers_ids_are_told_from_what_looks_like_them() {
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
        for page in [
            "https://linear.app/Shop/issue/ab2-12",
            "https://shop.atlassian.net/browse/AB2-12?x=1",
            "https://t.example/show?issue=abc-12",
        ] {
            assert!(is_issue(page), "{page}");
        }
        for page in ["https://example.com/a", "https://github.com/o/r/tree/ABC-1"] {
            assert!(!is_issue(page), "{page}");
        }
    }
}
