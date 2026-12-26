//! Images in what the owner writes in the Assistant mode: a tag stands in the words where one was
//! pasted or dropped, as in the prompt, and it goes with them. Numbers run per decision, session
//! and project line; what is no longer named in the words is not sent.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::home::Key;
use super::rich::{CardLines, CardLink};
use super::{App, State};
use crate::fleet::proto::server_capability;
use crate::fleet::view::app::{referenced, Action};
use crate::fleet::view::clipboard::MAX_IMAGE;

/// The images of one place, by their number.
pub type Images = Vec<(u32, PathBuf)>;

const TAG: &str = "[Image #";
/// `enter` sends nothing for this long after it took a completion.
const TOOK: Duration = Duration::from_millis(150);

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

/// How many tags `text` has.
pub(super) fn tags(mut text: &str) -> usize {
    let mut n = 0;
    while let Some(at) = next_tag(text) {
        n += 1;
        text = &text[at.end..];
    }
    n
}

/// ` · 1 image`, where the cut `shown` of `whole` hides a tag.
pub(super) fn hidden_images(whole: &str, shown: &str) -> String {
    match tags(whole) {
        n if n == tags(shown) => String::new(),
        1 => " · 1 image".to_owned(),
        n => format!(" · {n} images"),
    }
}

/// `text` in `style`, its tags bold and underlined.
pub(in crate::fleet::view) fn tag_spans(mut text: &str, style: Style) -> Vec<Span<'static>> {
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
pub(in crate::fleet::view) fn after(
    mut text: String,
    mut images: Images,
    there: &Images,
) -> (String, Images) {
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

impl State {
    /// The images the words `text` to item `id` name.
    pub(in crate::fleet::view) fn images_in(&self, id: i64, text: &str) -> Images {
        referenced(text, self.images.get(&id).cloned().unwrap_or_default())
    }

    /// Where the images of `text` to `id` are, for the lines printed on leaving.
    pub(super) fn image_files(&self, id: i64, text: &str) -> String {
        files_of(&self.images_in(id, text))
    }

    /// The images of project `key`'s line, off it.
    pub(in crate::fleet::view) fn line_images(&mut self, key: &Key) -> Images {
        self.start_images.remove(key).unwrap_or_default()
    }
}

/// ` Image #1: /tmp/a.png`, for each.
pub(super) fn files_of(images: &Images) -> String {
    let of = images.iter();
    of.map(|(n, p)| format!(" Image #{n}: {}.", p.display()))
        .collect()
}

impl App {
    /// The images that go with `a`, one of the owner's answers.
    pub(in crate::fleet::view) fn images_with(&self, a: &Action) -> Images {
        match a {
            Action::AssistantAnswer { id, text, .. }
            | Action::AssistantAnswers { id, text, .. }
            | Action::AssistantSay { id, text, .. } => self.assistant.images_in(*id, text),
            _ => Vec::new(),
        }
    }

    /// With nothing being written, start where the cursor is. Whether something is written now.
    pub(in crate::fleet::view) fn starts_writing(&mut self, now: Instant) -> bool {
        self.letters_go();
        if self.assistant.pasting_starts() {
            self.reply_fit(now);
            if self.assistant.on_page() && !self.page_can_write() {
                return false;
            }
            self.card_start_writing();
        }
        self.assistant.writing()
    }

    /// The image at `path` goes where the owner writes, as its tag.
    pub(in crate::fleet::view) fn assistant_image(&mut self, path: PathBuf, now: Instant) {
        if self.assistant.compose.is_some() {
            self.set_status("a note takes no images", true, now);
            return;
        }
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_IMAGE) {
            self.set_status("that image is over 25 MB", true, now);
            return;
        }
        if !self.starts_writing(now) {
            let text = "an image goes in what you write: open a decision or a session first";
            self.set_status(text, true, now);
            return;
        }
        let takes = self.assistant.here().is_none_or(|id| self.takes_images(id));
        let line = self.line_key().filter(|_| self.assistant.on_line());
        let st = &mut self.assistant;
        let images = match (line, st.here()) {
            (Some(key), _) => st.start_images.entry(key).or_default(),
            (None, Some(id)) => {
                if !takes {
                    let text = "this fleet server takes no images in an answer yet";
                    self.set_status(text, true, now);
                    return;
                }
                st.images.entry(id).or_default()
            }
            _ => return,
        };
        let id = images.iter().map(|(id, _)| *id).max().unwrap_or(0) + 1;
        images.push((id, path));
        let input = st.typing_mut();
        for c in format!("{TAG}{id}] ").chars() {
            input.insert(c);
        }
        self.say_edited();
        self.page_follow();
    }

    /// The tags on the lines of `out` from `from` on open their file.
    pub(super) fn image_links(&self, out: &mut CardLines, from: usize, id: i64) {
        let Some(images) = self.assistant.images.get(&id) else {
            return;
        };
        for (n, l) in out.lines.iter().enumerate().skip(from) {
            let mut col = 0;
            for s in &l.spans {
                let text = s.content.as_ref();
                let of = |(id, _): &&(u32, PathBuf)| text == format!("{TAG}{id}]");
                if let Some(url) = images.iter().find(of).and_then(|(_, p)| file_url(p)) {
                    out.links.push(CardLink {
                        line: n,
                        col,
                        text: text.to_owned(),
                        url,
                        fg: s.style.fg,
                        bold: true,
                    });
                }
                col += s.width();
            }
        }
    }

    /// `enter` just took a completion: a second one right after it sends nothing.
    pub(in crate::fleet::view) fn took_completion(&mut self, now: Instant) {
        self.assistant.took = Some(now + TOOK);
    }

    /// Whether this `enter` is that second one.
    pub(super) fn took_just_now(&self, now: Instant) -> bool {
        self.assistant.took.is_some_and(|until| now < until)
    }

    /// Whether what is written to item `id` can take an image.
    pub(super) fn takes_images(&self, id: i64) -> bool {
        let known = &self.snap.server_capabilities;
        let answers = (known.iter()).any(|c| c == server_capability::ASSISTANT_IMAGES);
        // Words to a session are a reply, as in the quick reply.
        answers || id < 0 || self.assistant.taken(id)
    }
}

fn file_url(path: &Path) -> Option<String> {
    reqwest::Url::from_file_path(path).ok().map(String::from)
}

/// Why the images of an answer could not be read, short enough for its row.
pub fn unread_image(e: &anyhow::Error) -> String {
    let e = e.to_string();
    let n: String = (e.split_once('#').map_or("", |(_, r)| r).chars())
        .take_while(char::is_ascii_digit)
        .collect();
    match e.contains(" is over ") {
        true => format!("image {n} is over 25 MB"),
        false => format!("image {n} can't be read"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_is_found_where_it_is_one() {
        assert_eq!(
            tags("[Image #1] and [Image #12], not [Image #] or [Image 1]"),
            2
        );
        let of = |t: &str| -> Vec<String> {
            let all = tag_spans(t, Style::new()).into_iter();
            all.map(|s| s.content.into_owned()).collect()
        };
        assert_eq!(of("the [Image #2] one"), ["the ", "[Image #2]", " one"]);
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
