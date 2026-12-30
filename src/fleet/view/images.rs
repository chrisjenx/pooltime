//! The tags (`[Image #1]`) that stand in what the owner writes where an image was pasted or dropped.

use std::path::PathBuf;

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

/// The images of one text, by their number.
pub(super) type Images = Vec<(u32, PathBuf)>;

const TAG: &str = "[Image #";

/// Where the next tag of `text` is, in bytes.
fn next_tag(text: &str) -> Option<std::ops::Range<usize>> {
    let mut from = 0;
    while let Some(at) = text[from..].find(TAG).map(|at| from + at) {
        let digits = &text[at + TAG.len()..];
        let n = digits.bytes().take_while(u8::is_ascii_digit).count();
        if n > 0 && digits[n..].starts_with(']') {
            return Some(at..at + TAG.len() + n + 1);
        }
        from = at + TAG.len();
    }
    None
}

/// `text` in `style`, its tags bold and underlined.
pub(super) fn tag_spans(mut text: &str, style: Style) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    while let Some(at) = next_tag(text) {
        if at.start > 0 {
            out.push(Span::styled(text[..at.start].to_owned(), style));
        }
        let tag = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        out.push(Span::styled(text[at.clone()].to_owned(), tag));
        text = &text[at.end..];
    }
    if !text.is_empty() || out.is_empty() {
        out.push(Span::styled(text.to_owned(), style));
    }
    out
}

/// `text` with the numbers of `images` after those of `there`.
pub(super) fn after(mut text: String, mut images: Images, there: &Images) -> (String, Images) {
    let base = there.iter().map(|(id, _)| *id).max().unwrap_or(0);
    if base > 0 {
        // Highest first, so `#1` is not rewritten inside an already renumbered `#11`.
        images.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (id, _) in &mut images {
            let to = format!("{TAG}{}]", *id + base);
            text = text.replace(&format!("{TAG}{id}]"), &to);
            *id += base;
        }
    }
    (text, images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_found_where_it_is_one() {
        let of = |t: &str| -> Vec<String> {
            let all = tag_spans(t, Style::new()).into_iter();
            all.map(|s| s.content.into_owned()).collect()
        };
        assert_eq!(of("the [Image #2] one"), ["the ", "[Image #2]", " one"]);
        assert_eq!(
            of("[Image #1][Image #12], not [Image #] or [Image 1]"),
            ["[Image #1]", "[Image #12]", ", not [Image #] or [Image 1]"]
        );
        assert_eq!(of("[Image #"), ["[Image #"]);
        assert_eq!(of(""), [""]);
    }

    #[test]
    fn numbers_go_on_after_those_there() {
        let p = |n: u32| (n, PathBuf::from(format!("/tmp/{n}.png")));
        let (text, images) = after(
            "[Image #1] [Image #2]".into(),
            vec![p(1), p(2)],
            &vec![p(1)],
        );
        assert_eq!(text, "[Image #2] [Image #3]");
        let ids: Vec<u32> = images.iter().map(|(n, _)| *n).collect();
        assert_eq!(ids, [3, 2]);
    }
}
