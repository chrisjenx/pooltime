//! Claude's markdown → Slack mrkdwn, with PR / Linear ticket links, and the local images a message
//! points at.

/// Escape the three characters Slack treats specially in text.
pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Slack escapes &, <, > in message text it sends us.
pub fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Links {
    /// `owner/repo` for `#1234` PR links.
    pub github: Option<String>,
    /// Linear workspace slug and ticket prefix including its dash (`acme`, `ACME-`).
    pub linear: Option<(String, String)>,
}

impl Links {
    /// Links for a session: its GitHub repo, and Linear only when both settings are configured.
    pub fn new(github: Option<String>, workspace: Option<&str>, prefix: Option<&str>) -> Links {
        let linear = match (workspace, prefix) {
            (Some(w), Some(p)) if !w.is_empty() && !p.is_empty() => {
                let p = if p.ends_with('-') {
                    p.to_string()
                } else {
                    format!("{p}-")
                };
                Some((w.to_string(), p))
            }
            _ => None,
        };
        Links { github, linear }
    }
}

/// The tail of a long message (the ask is usually at the end), cut on a line boundary, with code
/// fences kept balanced.
pub fn tail(md: &str, max: usize) -> String {
    let n = md.chars().count();
    if n <= max {
        return md.to_string();
    }
    let start: usize = md.char_indices().nth(n - max).map_or(0, |(i, _)| i);
    let from = md[start..].find('\n').map_or(start, |i| start + i + 1);
    let mut out = format!("…\n{}", &md[from..]);
    if out
        .lines()
        .filter(|l| l.trim_start().starts_with("```"))
        .count()
        % 2
        == 1
    {
        out.insert_str("…\n".len(), "```\n");
    }
    out
}

/// Markdown → mrkdwn: headings bold, bullets, bold, links, code kept verbatim (escaped).
pub fn mrkdwn(md: &str, links: &Links) -> String {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in md.lines() {
        let t = line.trim_start();
        if t.starts_with("```") {
            fenced = !fenced;
            out.push("```".to_string());
            continue;
        }
        if fenced {
            out.push(esc(line));
            continue;
        }
        let heading = t
            .strip_prefix('#')
            .map(|h| h.trim_start_matches('#'))
            .filter(|h| h.starts_with(' '));
        if let Some(h) = heading {
            out.push(format!("*{}*", inline(h.trim(), links).replace('*', "")));
        } else if let Some(b) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            let indent = &line[..line.len() - t.len()];
            out.push(format!("{indent}• {}", inline(b, links)));
        } else {
            out.push(inline(line, links));
        }
    }
    out.join("\n")
}

/// One line outside code fences: inline code kept verbatim, markdown links converted,
/// tickets/PRs linked.
fn inline(s: &str, links: &Links) -> String {
    let mut out = String::new();
    for (i, seg) in s.split('`').enumerate() {
        if i > 0 {
            out.push('`');
        }
        if i % 2 == 1 {
            out.push_str(&esc(seg));
        } else {
            out.push_str(&text(seg, links).replace("**", "*"));
        }
    }
    out
}

/// A URL as the target of a Slack `<url|label>` link: the characters that would end or split
/// the link (`<`, `>`, `|`) percent-encoded.
fn link_url(url: &str) -> String {
    url.replace('<', "%3C")
        .replace('>', "%3E")
        .replace('|', "%7C")
}

fn text(s: &str, links: &Links) -> String {
    let mut out = String::new();
    let mut prev = ' ';
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if let Some((label, url, used)) = md_link(rest) {
            out.push_str(
                &if url.starts_with("http://") || url.starts_with("https://") {
                    format!("<{}|{}>", link_url(url), esc(label))
                } else {
                    // Local file links show as names.
                    format!("`{}`", esc(label))
                },
            );
            i += used;
            prev = ')';
            continue;
        }
        if rest.starts_with("http://") || rest.starts_with("https://") {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ')' || c == '>')
                .unwrap_or(rest.len());
            out.push_str(&esc(&rest[..end]));
            i += end;
            prev = '/';
            continue;
        }
        if !prev.is_alphanumeric() {
            if let Some((ws, prefix)) = &links.linear {
                if let Some(n) = digits_after(rest, prefix) {
                    let id = &rest[..prefix.len() + n];
                    out.push_str(&format!("<https://linear.app/{ws}/issue/{id}|{id}>"));
                    i += id.len();
                    prev = '0';
                    continue;
                }
            }
            if let (Some(repo), Some(n)) = (
                &links.github,
                digits_after(rest, "#").filter(|n| (3..=6).contains(n)),
            ) {
                let num = &rest[1..1 + n];
                out.push_str(&format!("<https://github.com/{repo}/pull/{num}|#{num}>"));
                i += 1 + n;
                prev = '0';
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        out.push_str(&esc(&c.to_string()));
        prev = c;
        i += c.len_utf8();
    }
    out
}

/// Digit count right after `prefix`, if at least one digit follows and then a word boundary.
fn digits_after(s: &str, prefix: &str) -> Option<usize> {
    let rest = s.strip_prefix(prefix)?;
    let n = rest.chars().take_while(char::is_ascii_digit).count();
    let next = rest[n..].chars().next();
    (n > 0 && !next.is_some_and(|c| c.is_alphanumeric() || c == '_')).then_some(n)
}

/// `[label](url)` or `![alt](url)` at the start of `s`: (label, url, bytes used).
fn md_link(s: &str) -> Option<(&str, &str, usize)> {
    let skip = usize::from(s.starts_with("!["));
    let s2 = s[skip..].strip_prefix('[')?;
    let close = s2.find("](")?;
    let label = &s2[..close];
    if label.contains('\n') || label.contains('[') {
        return None;
    }
    let after = &s2[close + 2..];
    let end = after.find(')')?;
    let url = &after[..end];
    if url.contains(char::is_whitespace) {
        return None;
    }
    Some((label, url, skip + 1 + close + 2 + end + 1))
}

const IMAGE_EXT: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// Local image files a message links or names (mocks, screenshots), in order, deduplicated.
pub fn local_images(md: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for raw in md.split(|c: char| c.is_whitespace() || "()[]<>`'\"|,".contains(c)) {
        let p = raw.strip_prefix("file://").unwrap_or(raw);
        let lower = p.to_ascii_lowercase();
        if !p.starts_with('/') || !IMAGE_EXT.iter().any(|e| lower.ends_with(e)) {
            continue;
        }
        let path = p.replace("%20", " ");
        if !found.contains(&path) {
            found.push(path);
        }
    }
    found
}

/// Whether `path` names an image file we upload.
pub fn is_image(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    IMAGE_EXT.iter().any(|e| lower.ends_with(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_targets_cannot_break_out_of_the_link() {
        let out = mrkdwn("[x](https://e.test/a?b=1&c=<2>|evil)", &Links::default());
        assert_eq!(out, "<https://e.test/a?b=1&c=%3C2%3E%7Cevil|x>");
    }

    fn links() -> Links {
        Links::new(Some("acme/app".into()), Some("acme"), Some("ACME"))
    }

    #[test]
    fn converts_markdown_and_links_tickets_and_prs() {
        let md = "## Mocks\n**Two** options, see [compare.html](file:///tmp/a/compare.html) and [PR](https://x.y/p?a=1&b=2).\n- ACME-1742 merged in #3861, not XACME-1\n```\nlet a = ACME-1 < 2;\n```";
        let out = mrkdwn(md, &links());
        assert_eq!(
            out,
            "*Mocks*\n*Two* options, see `compare.html` and <https://x.y/p?a=1&b=2|PR>.\n• <https://linear.app/acme/issue/ACME-1742|ACME-1742> merged in <https://github.com/acme/app/pull/3861|#3861>, not XACME-1\n```\nlet a = ACME-1 &lt; 2;\n```"
        );
    }

    #[test]
    fn three_digit_pr_numbers_link_two_digit_ones_do_not() {
        assert_eq!(
            mrkdwn("see #123, not #12.", &links()),
            "see <https://github.com/acme/app/pull/123|#123>, not #12."
        );
    }

    #[test]
    fn no_links_without_a_repo_or_linear_settings() {
        let none = Links::new(None, Some("acme"), None);
        assert_eq!(none.linear, None);
        assert_eq!(mrkdwn("ACME-12 in #123", &none), "ACME-12 in #123");
    }

    #[test]
    fn inline_code_and_bare_urls_are_left_alone() {
        let out = mrkdwn(
            "run `ACME-1 #1234` then https://github.com/x/pull/1234#issue",
            &links(),
        );
        assert_eq!(
            out,
            "run `ACME-1 #1234` then https://github.com/x/pull/1234#issue"
        );
    }

    #[test]
    fn nested_bullets_keep_their_indent() {
        assert_eq!(mrkdwn("- a\n  * b", &Links::default()), "• a\n  • b");
    }

    #[test]
    fn tail_keeps_the_end_on_a_line_boundary_and_balances_fences() {
        let md = format!("{}\n```\ncode\n```\nWhich one?", "intro line\n".repeat(50));
        let t = tail(&md, 30);
        assert!(t.ends_with("Which one?") && t.starts_with("…\n"), "{t}");
        assert_eq!(
            t.lines().filter(|l| l.starts_with("```")).count() % 2,
            0,
            "{t}"
        );
        assert_eq!(tail("short", 30), "short");
    }

    #[test]
    fn finds_local_images_once() {
        let md = "[a.png](file:///Users/me/a.png) and ![b](/Users/me/b.JPG), again /Users/me/a.png, not https://x/c.png or rel.png";
        assert_eq!(local_images(md), vec!["/Users/me/a.png", "/Users/me/b.JPG"]);
        assert!(is_image("/x/y.WEBP") && !is_image("/x/y.txt"));
    }

    #[test]
    fn escapes_round_trip() {
        assert_eq!(unescape(&esc("a<b>&c")), "a<b>&c");
    }
}
