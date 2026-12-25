//! The one gate that every answer to a decision passes: it goes only where it is what the last frame
//! showed. Drawing notes what `enter` or `y` would send then ([`App::assistant_drew`]); whatever
//! came since, a key, a refresh or an answer that came back, makes it another.

use std::time::Instant;

use ratatui::text::Line;

use super::block::Fit;
use super::dialog::{Fill, Saw, Tab};
use super::page::{page_frame, page_width};
use super::reply::Given;
use super::{AItem, App};
use crate::fleet::dialog::DialogAnswer;

/// Said when nothing more of it can come in sight.
const TOO_SMALL: &str = "the window is too small to show it all: not sent";

/// How much of the owner's words a row of one line surely has.
const ROW_HAS: usize = 8;

/// What sending now does.
#[derive(Clone, Debug, PartialEq)]
struct Goes {
    id: i64,
    /// Of a dialog: what is asked, where it is open, and the answers.
    dialog: Option<(Saw, Tab, Vec<DialogAnswer>)>,
    text: String,
    images: String,
    /// What it does, as it is said before.
    does: Vec<(String, bool)>,
    /// "Send anyway?", with what `y` does.
    anyway: Vec<String>,
}

/// What a frame showed.
#[derive(Debug)]
pub(super) struct Frame {
    goes: Goes,
    /// It said what `enter` does then, and not that it waits.
    told: bool,
    /// All of it was in sight.
    whole: bool,
}

/// `text` without what wrapping and columns put in it.
fn packed(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Whether `lines` stand in `rows`, one under the other.
fn stand(lines: &[Line], rows: &[String]) -> bool {
    let lines: Vec<String> = lines.iter().map(|l| packed(&l.to_string())).collect();
    let is = |at: &[String]| at.iter().zip(&lines).all(|(r, l)| r.contains(l.as_str()));
    lines.is_empty() || rows.windows(lines.len()).any(is)
}

impl App {
    /// What `enter`, or `y`, sends as things stand.
    fn goes(&self) -> Option<Goes> {
        let st = &self.assistant;
        if let Some((i, f)) = self.dialog_here() {
            let asks = self.dialog_asks(&i, &f);
            let anyway = self.anyway_said(i.id, asks.as_ref());
            let text = f.text();
            return Some(Goes {
                id: i.id,
                images: st.image_files(i.id, &text),
                does: asks.map_or_else(Vec::new, |a| a.pieces(usize::MAX, false)),
                dialog: Some((self.dialog_shows(&i)?, f.tab, f.answers())),
                text,
                anyway,
            });
        }
        let id = st.here()?;
        let text = st.reply_text();
        let asks = self.send_asks();
        Some(Goes {
            id,
            dialog: None,
            images: st.image_files(id, &text),
            anyway: self.anyway_said(id, asks.as_ref()),
            does: asks.map_or_else(Vec::new, |a| a.pieces(usize::MAX, false)),
            text,
        })
    }

    /// The y/n that is asked about `id`, in its words.
    fn anyway_said(&self, id: i64, asks: Option<&super::asks::Asks>) -> Vec<String> {
        let Some(c) = self.assistant.confirm.as_ref().filter(|c| c.id == id) else {
            return Vec::new();
        };
        let (pieces, own) = self.anyway(asks);
        let does = pieces.into_iter().map(|(text, _)| text);
        does.chain(self.asked_lines(own))
            .chain([c.text.clone()])
            .collect()
    }

    /// A frame was drawn, `width` wide, with `rows` where the page or the card is.
    pub(in crate::fleet::view) fn assistant_drew(
        &self,
        width: usize,
        rows: &[String],
        now: Instant,
    ) {
        let on = self.mode == super::ViewMode::Assistant;
        let goes = self.goes().filter(|_| on);
        let frame = goes.map(|goes| {
            let dialog = self.dialog_here();
            let (told, whole) = match dialog {
                Some((i, f)) => {
                    let told = !self.dialog_waits(now) && !f.asleep && !f.changed;
                    (told, self.dialog_whole(&i, &f, width, rows, now))
                }
                None => (true, self.words_whole(width, rows, now)),
            };
            Frame { goes, told, whole }
        });
        self.assistant.frame.replace(frame);
    }

    /// Whether the owner's words, given where no dialog is, stand in `rows`.
    fn words_whole(&self, width: usize, rows: &[String], now: Instant) -> bool {
        let Some(r) = self.assistant.reply().filter(|r| r.has_typed()) else {
            return true;
        };
        // One that was refused is only asked about first, with all of its words.
        let st = &self.assistant;
        let refused = (st.here()).and_then(|id| st.returned.get(&id));
        if refused.is_some_and(|r| r.force) && !st.confirming() {
            return true;
        }
        let now_ms = self.wall_ms();
        let block = match self.assistant.card_open() {
            true => self.assistant_card_lines(width, rows.len().saturating_sub(1), now_ms),
            false => self.block_here(width, now_ms, now),
        };
        let rows: Vec<String> = rows.iter().map(|r| packed(r)).collect();
        // At a question that is not the open one they are on its row, cut at its end.
        let first = |t: &str| packed(t.lines().next().unwrap_or_default());
        let begins = |t: &str| first(t).chars().take(ROW_HAS).collect::<String>();
        let on_a_row = |t: &str| rows.iter().any(|r| r.contains(&begins(t)));
        let mut must = block.must.iter();
        match block.must.is_empty() {
            true => r.asked().iter().filter_map(Given::typed).all(on_a_row),
            // Long ones scroll, with how much is cut on a row of its own.
            false => must.all(|(from, end)| {
                let mut some = block.lines[*from..*end].windows(2.min(end - from).max(1));
                some.any(|l| stand(l, &rows))
            }),
        }
    }

    /// Whether all that counts for the answers `f` stands in `rows`.
    fn dialog_whole(
        &self,
        i: &AItem,
        f: &Fill,
        width: usize,
        rows: &[String],
        now: Instant,
    ) -> bool {
        let now_ms = self.wall_ms();
        let block = if self.assistant.card_open() {
            self.assistant_card_lines(width, rows.len().saturating_sub(1), now_ms)
        } else {
            let b = self.assistant_brief_of(i, None, now_ms);
            let frame = page_frame(page_width(width), Fit::LEAST);
            self.dialog_block(i, "", &b, f, Vec::new(), &frame, self.dialog_waits(now))
        };
        let rows: Vec<String> = rows.iter().map(|r| packed(r)).collect();
        let head = block.head.into_iter();
        let mut must = (head.chain(block.must)).chain(block.pinned.last().copied());
        must.all(|(from, end)| stand(&block.lines[from..end], &rows))
    }

    /// A frame was drawn: with all of it in sight the window is no longer too small.
    pub(in crate::fleet::view) fn assistant_fits(&mut self) {
        let frame = self.assistant.frame.borrow();
        if frame.as_ref().is_none_or(|f| f.whole) {
            drop(frame);
            self.status.take_if(|s| s.text == TOO_SMALL);
        }
    }

    /// Whether what is about to go is what the last frame showed, all of it. If not it comes in
    /// sight, and that is said.
    pub(super) fn gate(&mut self, now: Instant) -> bool {
        let seen = match (self.assistant.frame.borrow().as_ref(), self.goes()) {
            // Words to a session answer no question.
            (_, Some(g)) if g.id < 0 => return true,
            (Some(f), Some(g)) => (f.told && f.goes == g).then_some(f.whole),
            _ => None,
        };
        if seen == Some(true) {
            return true;
        }
        let at = |app: &App| {
            let page = app.assistant.page.as_ref().map(super::page::Page::scrolled);
            (
                app.assistant.card.as_ref().map(|c| (c.scroll, c.moved)),
                page,
            )
        };
        let was = at(self);
        self.part_seen();
        let (text, bad) = match seen {
            Some(_) if at(self) == was => (TOO_SMALL, true),
            Some(_) => ("not all of it was on screen: look again", false),
            None => ("it was not on screen like this yet: look again", false),
        };
        self.set_status(text, bad, now);
        false
    }
}

#[cfg(test)]
impl super::State {
    /// The words of the answer to `id` that came back.
    pub fn returned_text(&self, id: i64) -> Option<String> {
        self.returned.get(&id).map(|r| r.words.text.clone())
    }

    /// Image 1 of the words to `id` is another file.
    pub fn swap_image(&mut self, id: i64, path: &str) {
        self.images.insert(id, vec![(1, path.into())]);
    }

    /// Nothing was drawn yet.
    pub fn forget_frame(&self) {
        self.frame.replace(None);
    }
}
