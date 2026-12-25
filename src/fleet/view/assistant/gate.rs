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
    /// The question that was not all on screen yet.
    unread: Option<usize>,
}

/// What of a question was on screen: it goes once all of it was, however long it is.
#[derive(Debug, Default)]
pub(super) struct Read {
    text: String,
    lines: Vec<String>,
    had: std::collections::BTreeSet<usize>,
    whole: bool,
}

impl Read {
    /// `rows` are on screen, and `lines` are those of the question.
    fn see(&mut self, text: String, lines: &[Line], rows: &[String]) {
        let drawn: Vec<String> = lines.iter().map(|l| packed(&l.to_string())).collect();
        if self.text != text {
            *self = Read {
                text,
                ..Read::default()
            };
        }
        if self.lines != drawn {
            (self.lines, self.had) = (drawn, Default::default());
        }
        // Each row is one of them at most, in the longest run that it is in: some lines are alike. One
        // alone may stand in any row.
        let mut free: Vec<Option<&String>> = rows.iter().map(Some).collect();
        let least = self.lines.len().min(2);
        loop {
            let run = |r: usize, l: usize| {
                let there = free[r..].iter().zip(&self.lines[l..]);
                there
                    .take_while(|(r, l)| r.is_some_and(|r| r.contains(l.as_str())))
                    .count()
            };
            let all = (0..free.len()).flat_map(|r| (0..self.lines.len()).map(move |l| (r, l)));
            let new = |l: usize, n: usize| (l..l + n).filter(|l| !self.had.contains(l)).count();
            let best = all
                .map(|(r, l)| (run(r, l), r, l))
                .max_by_key(|(n, r, l)| (*n, new(*l, *n), std::cmp::Reverse((*l, *r))));
            let Some((n, r, l)) = best.filter(|(n, ..)| *n >= least.max(1)) else {
                break;
            };
            free[r..r + n].fill(None);
            self.had.extend(l..l + n);
        }
        self.whole |= self.had.len() == lines.len();
    }

    /// Where to read on: at the last line before the first that was not on screen.
    fn next(&self) -> usize {
        let next = (0..).find(|n| !self.had.contains(n));
        next.unwrap_or_default().saturating_sub(1)
    }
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
            let (told, whole, unread) = match dialog {
                Some((i, f)) => {
                    let told = !self.dialog_waits(now) && !f.asleep && !f.changed;
                    let (whole, unread) = self.dialog_whole(&i, &f, width, rows, now);
                    (told, whole, unread)
                }
                None => (true, self.words_whole(width, rows, now), None),
            };
            Frame {
                goes,
                told,
                whole,
                unread,
            }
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

    /// Whether all of question `n` of item `id`, `text`, was on screen.
    pub(super) fn has_read(&self, id: i64, n: usize, text: &str) -> bool {
        let read = self.assistant.read.borrow();
        read.get(&(id, n))
            .is_some_and(|r| r.whole && r.text == text)
    }

    /// Whether all that counts for the answers `f` stands in `rows`, and the question that was not all
    /// on screen yet.
    fn dialog_whole(
        &self,
        i: &AItem,
        f: &Fill,
        width: usize,
        rows: &[String],
        now: Instant,
    ) -> (bool, Option<usize>) {
        let now_ms = self.wall_ms();
        let block = if self.assistant.card_open() {
            self.assistant_card_lines(width, rows.len().saturating_sub(1), now_ms)
        } else {
            let b = self.assistant_brief_of(i, None, now_ms);
            let frame = page_frame(page_width(width), Fit::LEAST);
            self.dialog_block(i, "", &b, f, Vec::new(), &frame, self.dialog_waits(now))
        };
        let rows: Vec<String> = rows.iter().map(|r| packed(r)).collect();
        let (from, end) = block.asked.unwrap_or_default();
        // One that is looked at in passing is there with the answer.
        let long = end - from > super::dialog::ASK_MOST || block.head != block.asked;
        let unread = match f.tab {
            Tab::Question(n) => {
                let text = self.dialog_asked(i, f);
                let mut read = self.assistant.read.borrow_mut();
                read.retain(|(id, _), _| *id == i.id);
                let read = read.entry((i.id, n)).or_default();
                read.see(text, &block.lines[from..end], &rows);
                (!read.whole && long).then_some(n)
            }
            Tab::Submit => {
                let frame = page_frame(page_width(width), Fit::LEAST);
                self.dialog_unread(i, f, frame.edge.saturating_sub(frame.indent).max(8))
            }
            Tab::Job => None,
        };
        let head = block.head.filter(|_| !long).into_iter();
        let mut must = (head.chain(block.must)).chain(block.pinned.last().copied());
        let there = must.all(|(from, end)| stand(&block.lines[from..end], &rows));
        (there && unread.is_none(), unread)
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
        let unread = self
            .assistant
            .frame
            .borrow()
            .as_ref()
            .and_then(|f| f.unread);
        if let Some(n) = unread.filter(|_| seen == Some(false)) {
            return self.read_on(n, now);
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

impl App {
    /// Question `n` was not all on screen: the card has it, from its first line that was not. Nothing
    /// goes yet.
    fn read_on(&mut self, n: usize, now: Instant) -> bool {
        if let Some((_, mut f)) = self.dialog_here().filter(|(_, f)| f.several()) {
            f.tab = Tab::Question(n);
            self.dialog_put(f);
        }
        if !self.assistant.card_open() {
            self.page_deeper(now);
            if let Some(c) = self.assistant.card.as_mut() {
                c.to_ask = true;
            }
        } else {
            let rows = self.page + 1;
            let at = |app: &App| {
                let card = app.assistant_card_lines(app.width as usize, app.page, app.wall_ms());
                (app.assistant.card_at(&card, rows), card.asked)
            };
            let (was, asked) = at(self);
            let id = self.assistant.card.as_ref().map(|c| c.id);
            let read = self.assistant.read.borrow();
            let next = id.and_then(|id| read.get(&(id, n)).map(Read::next));
            drop(read);
            let to = asked.map_or(0, |(from, _)| from) + next.unwrap_or_default();
            self.card_scroll(to as isize - was as isize);
            if was == at(self).0 {
                self.set_status(TOO_SMALL, true, now);
                return false;
            }
        }
        let text = "all of its question: read it, then enter";
        self.set_status(text, false, now);
        self.assistant.pause(now, text);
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
