//! The one gate that every answer to a decision passes: it goes only where it is what the last frame
//! showed. Drawing notes what `enter` or `y` would send then ([`App::assistant_drew`]); whatever
//! came since, a key, a refresh or an answer that came back, makes it another.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use ratatui::text::Line;

use super::block::Fit;
use super::dialog::{Fill, Saw, Tab};
use super::page::{page_frame, page_width};
use super::reply::Given;
use super::rich::{rows_noted, CardLines, Row};
use super::{AItem, App};
use crate::fleet::dialog::DialogAnswer;

/// Said when nothing more of it can come in sight.
const TOO_SMALL: &str = "the window is too small to show it all: not sent";

const LOOK: &str = "not all of it was on screen: look again";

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
    /// What was not all on screen yet: a question, or the answers together.
    unread: Option<Tab>,
}

/// What of a question was on screen, by the places of its rows: it goes once all of it was, however long it
/// is.
#[derive(Clone, Debug, Default)]
pub(super) struct Read {
    text: String,
    cut: Cut,
    had: BTreeSet<usize>,
    whole: bool,
}

/// How the rows of a question are cut: on the card or the page, on its own tab or beside the answers
/// together, at which width, and how many there are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cut {
    card: bool,
    together: bool,
    width: usize,
    of: usize,
}

/// The place of the answers together beside those of the questions.
const ANSWERS: usize = usize::MAX;

impl Read {
    /// `rows` are on screen.
    fn see(&mut self, text: String, cut: Cut, rows: impl Iterator<Item = usize>) {
        if self.text != text {
            *self = Read {
                text,
                ..Read::default()
            };
        }
        if self.cut != cut {
            (self.cut, self.had) = (cut, BTreeSet::new());
        }
        self.had.extend(rows.filter(|n| *n < cut.of));
        self.whole |= self.had.len() == cut.of;
    }

    /// The first row that was not on screen.
    fn next(&self) -> usize {
        (0..).find(|n| !self.had.contains(n)).unwrap_or_default()
    }
}

/// What `rows` have of the kind that `of` takes.
fn of_kind(rows: &[Row], of: fn(&Row) -> Option<usize>) -> BTreeSet<usize> {
    rows.iter().filter_map(of).collect()
}

fn read(r: &Row) -> Option<usize> {
    match r {
        Row::Read(n) => Some(*n),
        _ => None,
    }
}

/// The questions that `rows` have beside the answers together: which, how many rows each has, and those.
fn asks(rows: &[Row]) -> BTreeMap<(usize, usize), BTreeSet<usize>> {
    let mut all = BTreeMap::<_, BTreeSet<_>>::new();
    for r in rows {
        if let Row::Asks { n, at, of } = r {
            all.entry((*n, *of)).or_default().insert(*at);
        }
    }
    all
}

/// What a card has in sight, wherever it is scrolled to.
pub(super) struct Sights<'a> {
    card: &'a CardLines,
    rows: usize,
    most: usize,
}

impl Sights<'_> {
    pub fn at(&self, scroll: usize) -> Vec<usize> {
        crate::fleet::view::ui::card_sight(self.card, self.rows, scroll)
    }

    /// The furthest scroll, none past the line `upto`, with all of `lines` in sight.
    pub fn last(&self, upto: usize, lines: &[usize]) -> Option<usize> {
        let has = |n: &usize| {
            let s = self.at(*n);
            lines.iter().all(|l| s.contains(l))
        };
        (0..=upto.min(self.most)).rev().find(has)
    }
}

/// The questions that `card` has whole beside the answers together.
fn whole_beside(card: &CardLines) -> BTreeSet<usize> {
    let rows = card.lines.iter().flat_map(rows_noted);
    let of = |r| match r {
        Row::Asks { n, .. } => Some(n),
        _ => None,
    };
    rows.filter_map(of).collect()
}

/// How a screen has what an answer needs.
struct There {
    whole: bool,
    unread: Option<Tab>,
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
        noted: &[Row],
        now: Instant,
    ) {
        self.keys_were_for(now);
        let on = self.mode == super::ViewMode::Assistant;
        let goes = self.goes().filter(|_| on);
        let frame = goes.map(|goes| {
            let dialog = self.dialog_here();
            let (told, whole, unread) = match dialog {
                Some((i, f)) => {
                    let told = !self.dialog_waits(now) && !f.asleep && !f.changed;
                    let mut read = self.assistant.read.borrow_mut();
                    let there = self.dialog_there(&i, &f, width, noted, now, &mut read);
                    let whole = there.whole && !self.assistant.reads_on.get();
                    (told, whole, there.unread)
                }
                None => {
                    // What was read counts until the owner looks at something else.
                    self.assistant.read.borrow_mut().clear();
                    (true, self.words_whole(width, rows, now), None)
                }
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

    /// `enter` reads on first, and says so.
    pub(in crate::fleet::view) fn assistant_reads_on(&self, on: bool) {
        self.assistant.reads_on.set(on);
    }

    /// Whether `enter` does what it says on a screen `width` wide that has `noted`.
    pub(in crate::fleet::view) fn assistant_sends_from(
        &self,
        width: usize,
        noted: &[Row],
        now: Instant,
    ) -> bool {
        if self.mode != super::ViewMode::Assistant {
            return true;
        }
        let Some((i, f)) = self.dialog_here() else {
            return true;
        };
        let mut read = self.assistant.read.borrow().clone();
        let there = self.dialog_there(&i, &f, width, noted, now, &mut read);
        match f.tab {
            Tab::Job => true,
            // `enter` goes to the answers together, but where it was reading.
            Tab::Question(_) if f.several() => {
                !self.assistant.card_open() || there.unread != Some(f.tab)
            }
            _ => there.whole,
        }
    }

    /// The decision's dialog with the least around it, or its card, on a screen of `width`.
    fn dialog_lines(&self, i: &AItem, f: &Fill, width: usize, now: Instant) -> CardLines {
        let now_ms = self.wall_ms();
        if self.assistant.card_open() {
            return self.assistant_card_lines(width, self.page, now_ms);
        }
        let b = self.assistant_brief_of(i, None, now_ms);
        let frame = page_frame(page_width(width), Fit::LEAST);
        self.dialog_block(i, "", &b, f, Vec::new(), &frame, self.dialog_waits(now))
    }

    /// Whether all that counts for the answers `f` is among `noted`, and what was not all on screen yet:
    /// `read` has that.
    fn dialog_there(
        &self,
        i: &AItem,
        f: &Fill,
        width: usize,
        noted: &[Row],
        now: Instant,
        read_of: &mut std::collections::HashMap<(i64, usize), Read>,
    ) -> There {
        let card = self.assistant.card_open();
        let block = self.dialog_lines(i, f, width, now);
        let cut = Cut {
            card,
            together: f.tab == Tab::Submit,
            width,
            of: block.reads,
        };
        let rows = of_kind(noted, read);
        read_of.retain(|(id, _), _| *id == i.id);
        let asked = |n: usize| {
            let one = Fill {
                tab: Tab::Question(n),
                ..f.clone()
            };
            self.dialog_asked(i, &one)
        };
        let unread = match f.tab {
            Tab::Question(n) => {
                let r = read_of.entry((i.id, n)).or_default();
                r.see(asked(n), cut, rows.iter().copied());
                (!r.whole).then_some(f.tab)
            }
            Tab::Submit => {
                for ((n, of), rows) in asks(noted) {
                    if n < f.of.len() {
                        let r = read_of.entry((i.id, n)).or_default();
                        r.see(asked(n), Cut { of, ..cut }, rows.into_iter());
                    }
                }
                let mut all = f.text();
                for n in 0..f.of.len() {
                    all.push_str(&asked(n));
                }
                let r = read_of.entry((i.id, ANSWERS)).or_default();
                r.see(all, cut, rows.iter().copied());
                // Only the card scrolls: what the page has no room for goes from there.
                let all = r.whole && (card || (0..block.reads).all(|n| rows.contains(&n)));
                let was = |n: &usize| {
                    let r = read_of.get(&(i.id, *n));
                    r.is_some_and(|r| r.whole && r.text == asked(*n))
                };
                let left: Vec<usize> = (0..f.of.len()).filter(|n| !was(n)).collect();
                // The card has some of them with their answers, a screen at a time.
                let there = whole_beside(&block);
                let first = left.iter().find(|n| !card || !there.contains(n));
                let some = (!all || !left.is_empty()).then_some(Tab::Submit);
                first.map(|n| Tab::Question(*n)).or(some)
            }
            Tab::Job => None,
        };
        let there = self.needed(&block, f).iter().all(|r| noted.contains(r));
        let some = block.reads == 0 || !rows.is_empty();
        There {
            whole: there && some && unread.is_none(),
            unread,
        }
    }

    /// What of `block` has to be in sight at once with a row of the question: what is picked and written,
    /// and what `enter` does.
    fn needed(&self, block: &CardLines, f: &Fill) -> Vec<Row> {
        let all = block.lines.iter().flat_map(rows_noted);
        all.filter(|r| match r {
            // The answers together were read.
            Row::Must(_) => f.tab != Tab::Submit,
            Row::Does(_) => true,
            _ => false,
        })
        .collect()
    }

    /// A frame was drawn: with all of it in sight the window is no longer too small.
    pub(in crate::fleet::view) fn assistant_fits(&mut self) {
        let frame = self.assistant.frame.borrow();
        if frame.as_ref().is_none_or(|f| f.whole) {
            drop(frame);
            self.status.take_if(|s| s.text == TOO_SMALL);
        }
    }

    pub(super) fn is_too_small(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.text == TOO_SMALL)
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
        if seen == Some(false) && self.dialog_here().is_some() {
            return match unread {
                Some(tab) => self.read_on(tab, now),
                None => self.bring(now),
            };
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
            Some(_) => (LOOK, false),
            None => ("it was not on screen like this yet: look again", false),
        };
        self.set_status(text, bad, now);
        false
    }
}

impl App {
    /// What `tab` has was not all on screen: the card has it, a screen at a time from the last row that was.
    /// Nothing goes yet.
    pub(super) fn read_on(&mut self, tab: Tab, now: Instant) -> bool {
        if let Some((_, mut f)) = self.dialog_here().filter(|(_, f)| f.tab != tab) {
            f.tab = tab;
            self.dialog_put(f);
        }
        let opens = !self.assistant.card_open();
        if opens {
            self.page_deeper(now);
        }
        let Some(to) = self.card_reads(tab) else {
            return self.too_small(now);
        };
        self.card_to(to);
        if let Some(c) = self.assistant.card.as_mut().filter(|_| opens) {
            // Until it is scrolled it stays there, whatever comes above it.
            if matches!(tab, Tab::Question(_)) {
                (c.to_ask, c.moved) = (true, false);
            }
        }
        self.drop_notice();
        let text = match tab {
            Tab::Submit => "your answers: read on, then enter",
            _ => "all of its question: read it, then enter",
        };
        self.set_status(text, false, now);
        self.assistant.pause(now, text);
        false
    }

    /// Whether the open card has rows of `tab` that were not on screen.
    pub(super) fn reads_here(&self, tab: Tab) -> bool {
        let frame = self.assistant.frame.borrow();
        self.assistant.card_open() && frame.as_ref().and_then(|f| f.unread) == Some(tab)
    }

    /// On the card with the answers together: the first question that was not read and is not whole there.
    pub(super) fn next_unread(&self) -> Option<Tab> {
        if !self.assistant.card_open() {
            return None;
        }
        let (i, f) = self.dialog_here()?;
        let read = self.assistant.read.borrow();
        let was = |n: usize| {
            let one = Fill {
                tab: Tab::Question(n),
                ..f.clone()
            };
            let r = read.get(&(i.id, n));
            r.is_some_and(|r| r.whole && r.text == self.dialog_asked(&i, &one))
        };
        let there = whole_beside(&self.card_ready());
        let next = (0..f.of.len()).find(|n| !was(*n) && !there.contains(n));
        next.map(Tab::Question)
    }

    /// All of it was read: what is picked and what `enter` does come in sight together.
    fn bring(&mut self, now: Instant) -> bool {
        let was = self
            .assistant
            .page
            .as_ref()
            .map(super::page::Page::scrolled);
        if !self.assistant.card_open() {
            self.part_seen();
            if self
                .assistant
                .page
                .as_ref()
                .map(super::page::Page::scrolled)
                != was
            {
                self.set_status(LOOK, false, now);
                return false;
            }
            if self.assistant.confirming() {
                return self.too_small(now);
            }
            let old = self.assistant.card.take();
            self.page_deeper(now);
            if let Some(to) = self.card_sends() {
                self.card_to(to);
                self.set_status(LOOK, false, now);
                self.assistant.pause(now, LOOK);
                return false;
            }
            self.assistant.card = old;
            return self.too_small(now);
        }
        match self.card_sends().filter(|to| *to != self.card_scrolled()) {
            Some(to) => {
                self.card_to(to);
                self.set_status(LOOK, false, now);
                self.assistant.pause(now, LOOK);
            }
            None => return self.too_small(now),
        }
        false
    }

    fn too_small(&mut self, now: Instant) -> bool {
        self.set_status(TOO_SMALL, true, now);
        false
    }

    /// The card as it says what `enter` sends, not that it reads on.
    fn card_ready(&self) -> CardLines {
        let on = self.assistant.reads_on.replace(false);
        let card = self.assistant_card_lines(self.width as usize, self.page, self.wall_ms());
        self.assistant.reads_on.set(on);
        card
    }

    fn card_scrolled(&self) -> usize {
        self.assistant.card_at(&self.card_ready(), self.page + 1)
    }

    pub(super) fn card_to(&mut self, to: usize) {
        self.card_scroll(to as isize - self.card_scrolled() as isize);
    }

    /// The places of the lines that `card` has in sight, scrolled to each of `at`, and how far it goes.
    pub(super) fn card_sights<'a>(&self, card: &'a CardLines) -> Sights<'a> {
        let rows = self.page + 1;
        let most = match card.len() > rows {
            true => card.len().saturating_sub(rows.saturating_sub(2)),
            false => 0,
        };
        Sights { card, rows, most }
    }

    /// Where the card has the next rows that were not read, under the last that was.
    fn card_reads(&self, tab: Tab) -> Option<usize> {
        let id = self.assistant.card.as_ref()?.id;
        let card = self.card_ready();
        let cut = Cut {
            card: true,
            together: tab == Tab::Submit,
            width: self.width as usize,
            of: card.reads,
        };
        let n = match tab {
            Tab::Question(n) => n,
            _ => ANSWERS,
        };
        let next = self.assistant.read.borrow().get(&(id, n)).map_or(0, |r| {
            if r.cut == cut {
                r.next()
            } else {
                0
            }
        });
        let place = |n: usize| {
            let is = |l: &Line| rows_noted(l).any(|r| r == Row::Read(n));
            card.lines.iter().position(is)
        };
        let at = place(next)?;
        let before = next.checked_sub(1).and_then(place);
        let sights = self.card_sights(&card);
        let of = before.and_then(|before| sights.last(before, &[before, at]));
        of.or_else(|| sights.last(at, &[at]))
    }

    /// Where the card has a row of the question with what is picked and what `enter` does, the nearest.
    fn card_sends(&self) -> Option<usize> {
        let (_, f) = self.dialog_here()?;
        let card = self.card_ready();
        let needed = self.needed(&card, &f);
        let is = |l: &Line, r: &Row| rows_noted(l).any(|x| x == *r);
        let places: Vec<usize> = (needed.iter())
            .filter_map(|r| card.lines.iter().position(|l| is(l, r)))
            .collect();
        let asked: Vec<usize> = (0..card.len())
            .filter(|n| rows_noted(&card.lines[*n]).any(|r| matches!(r, Row::Read(_))))
            .collect();
        let was = self.assistant.card_at(&card, self.page + 1);
        let sights = self.card_sights(&card);
        let fits = |n: usize| {
            let s = sights.at(n);
            let some = asked.is_empty() || asked.iter().any(|n| s.contains(n));
            some && places.iter().all(|n| s.contains(n))
        };
        let mut all: Vec<usize> = (0..=sights.most).collect();
        all.sort_by_key(|n| n.abs_diff(was));
        all.into_iter().find(|n| fits(*n))
    }

    /// Where a card in hand goes on: the last line in sight stays as the first, and the first step that
    /// was not in sight comes with what stands before it.
    pub(super) fn card_on(&self, down: bool) -> Option<usize> {
        let card = self.card_ready();
        let was = self.assistant.card_at(&card, self.page + 1);
        let sights = self.card_sights(&card);
        let now = sights.at(was.min(sights.most));
        // Those that stay over the rest are not where one reads.
        let run = |mut all: Vec<usize>| {
            let mut best: Vec<usize> = Vec::new();
            while !all.is_empty() {
                let n = (1..all.len()).find(|n| all[*n] != all[n - 1] + 1);
                let rest = all.split_off(n.unwrap_or(all.len()));
                if all.len() > best.len() {
                    best = all;
                }
                all = rest;
            }
            best
        };
        let run = run(now);
        let (first, last) = (*run.first()?, *run.last()?);
        if !down {
            let before = first.checked_sub(1)?;
            let mut up = 0..was;
            let has = |s: &[usize]| s.contains(&first) && s.contains(&before);
            return up.find(|n| has(&sights.at(*n))).or(was.checked_sub(1));
        }
        let step = card
            .together
            .iter()
            .filter(|t| t.step > last)
            .min_by_key(|t| t.step);
        let stay = step
            .map_or(last, |t| t.from.min(last))
            .max(first + 1)
            .min(last);
        let to = sights.last(stay, &[stay, last + 1]);
        to.filter(|to| *to > was).or(Some(was + 1))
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

    /// How many rows of question `n` of `id` were on screen, and how many it has.
    pub fn rows_read(&self, id: i64, n: usize) -> (usize, usize) {
        let read = self.read.borrow();
        read.get(&(id, n))
            .map_or((0, 0), |r| (r.had.len(), r.cut.of))
    }

    /// Whether all that an answer needs was in the last frame.
    pub fn frame_whole(&self) -> bool {
        self.frame.borrow().as_ref().is_some_and(|f| f.whole)
    }

    /// Letters wait until `until`.
    pub fn letters_wait(&self, until: Instant) {
        self.hush.set(Some((until, "wait")));
    }

    /// Nothing was read yet.
    pub fn forget_read(&self) {
        self.read.borrow_mut().clear();
    }

    /// Nothing was drawn yet.
    pub fn forget_frame(&self) {
        self.frame.replace(None);
    }
}
