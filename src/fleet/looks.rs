//! What a session's message links to that the owner can open: pictures, pages, notes and web
//! links, taken from the message by code. Never read or checked here, only named.

use serde::{Deserialize, Serialize};

/// Links kept of one message.
pub const MAX_LOOKS: usize = 8;
const MAX_LABEL: usize = 80;
const MAX_TARGET: usize = 1000;
/// How far a bracket is looked for its end, so a line of open ones costs little.
const MAX_LINK: usize = 2000;
/// And of all brackets of a message together.
const MAX_SCAN: usize = 200_000;
const FILES: &[&str] = &[
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".svg", ".html", ".htm", ".md", ".pdf",
];

/// One thing to look at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    /// What the message calls it, on one line; its file name or address where it has no words.
    pub label: String,
    /// An `https://` address, or a path on the session's machine (from `/` or `~/`).
    pub target: String,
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
        out.push(Look { label, target });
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
        let bare = ["https://", "/", "~/"].iter().any(|p| rest.starts_with(p));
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
    if let Some(rest) = raw.strip_prefix("https://") {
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
    let path = path.replace("%20", " ");
    let lower = path.to_ascii_lowercase();
    if !FILES.iter().any(|e| lower.ends_with(e))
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

fn host_of(target: &str) -> Option<&str> {
    let rest = target.strip_prefix("https://")?;
    rest.split(['/', '?', '#']).next()
}

fn name_of(target: &str) -> &str {
    match target.strip_prefix("https://") {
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
            "[code](src/main.rs) and /usr/bin/env, and/or a/b.png",
            "http://127.0.0.1:3000/a.png",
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
        let of = |text: &str| looks(text, "/Users/ann/shop")[0].target.clone();
        assert_eq!(of("[x](a.png)"), "~/shop/a.png");
        assert_eq!(of("/Users/ann/b.png"), "~/b.png");
        // Another's would open another file from `~/`.
        assert_eq!(of("/Users/bob/b.png"), "/Users/bob/b.png");
        let text = "See `/Users/ann/a` and /w/Users/ann/b.";
        assert_eq!(
            from_home(text, "/Users/ann"),
            "See `~/a` and /w/Users/ann/b."
        );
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
        let many: String = (0..20).map(|n| format!("[n{n}](/{n}.png) ")).collect();
        assert_eq!(found(&many).len(), MAX_LOOKS);
        assert_eq!(found(&many)[7].0, "n7");
        assert!(!found("[/Users/me/a.png](/Users/me/a.png)")[0]
            .0
            .contains("/Users"));
    }
}
