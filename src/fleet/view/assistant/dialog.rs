//! A decision as Claude Code's own question dialog, filled in by the assistant: the questions of
//! [`ItemBrief::dialog`], a tab each, what stands picked at each, and the keys. The pointer is the
//! answer: what `enter` sends is what it is on. The assistant's own choice has a mark that never
//! moves ([`MARK`]), apart from the pointer and from what the session recommends.
//!
//! [`ItemBrief::dialog`]: crate::fleet::proto::ItemBrief::dialog

mod about;
pub(super) mod draw;
mod job;
pub(super) use job::is_job;
mod made;

pub(super) use about::ASK_MOST;

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::asks::{Asks, Unit};
use super::first::Stage;
use super::reply::Reply;
use super::rich::{Linker, Names};
use super::sends::Words;
use super::todo::as_written;
use super::{brief, clock, item_peek, once, AItem, App, Field, Reads, State, SENT_KINDS};
use crate::fleet::ask;
use crate::fleet::decision::named_on_the_way;
use crate::fleet::dialog::{as_text, DialogAnswer};
use crate::fleet::guess;
use crate::fleet::proto::{
    server_capability, DialogOption, DialogQuestion, OptionMeans, PickBasis,
};
use crate::fleet::view::app::Action;
use crate::fleet::view::input::Input;
use pooltime_plugin::Question;

/// The assistant's own choice, wherever it shows.
pub(super) const MARK: &str = "✦";
/// The option that is a text field, after the others.
pub(super) const OWN: &str = "Type something else";
/// `enter` does nothing for this long after the cursor came to a decision by itself: its pointer
/// may stand already.
pub(super) const ARRIVED: Duration = Duration::from_millis(600);

/// Whether a guess of the assistant's stands picked when its dialog opens, so that one `enter`
/// sends it. Without that it is only marked, as something lasting is, and `tab` picks it. What the
/// owner's own rule or answer gives always stands.
pub(super) const GUESS_STANDS: bool = false;

/// Whether what the assistant would pick for `q` stands picked before the owner did anything: the
/// one place that decides it.
fn stands(q: &DialogQuestion) -> bool {
    !q.lasting && (GUESS_STANDS || !is_guess(q))
}

/// [`named_on_the_way`].
fn once_on_the_way(q: &DialogQuestion) -> bool {
    let options = q.options.iter();
    let options = options.flat_map(|o| [o.label.as_str(), o.description.as_deref().unwrap_or("")]);
    let of: Vec<&str> = [q.header.as_str(), q.question.as_str()]
        .into_iter()
        .chain(options)
        .collect();
    once::once("on the way", &of, || named_on_the_way(q))
}

/// Whether the pick of `q` rests on nothing of the owner's. Asking the session is no guess.
fn is_guess(q: &DialogQuestion) -> bool {
    let owners = matches!(q.basis, Some(PickBasis::Rule | PickBasis::Answer));
    !owners && !q.pick.iter().any(|n| asks(q, *n))
}

/// Whether option `n` of `q` has the session asked for what is missing.
fn asks(q: &DialogQuestion, n: usize) -> bool {
    let o = q.options.get(n);
    o.is_some_and(|o| o.means == Some(OptionMeans::Ask))
}

/// What of a dialog is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    /// What there is to do, where that and the question don't fit a screen together.
    Job,
    Question(usize),
    /// Every answer of a dialog with several questions, to send them.
    Submit,
}

/// One question and what stands at it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Slot {
    pub q: DialogQuestion,
    /// The row the pointer is on, from 0; the last is the owner's own words. With one answer to
    /// give that is the answer; where any may be picked it is only the row.
    pub at: Option<usize>,
    /// What is ticked, where any may be picked.
    pub boxes: Vec<bool>,
    /// The owner's own words; with the pointer on an option they are a note to that.
    pub words: Input,
    /// The owner ticked or unticked a box.
    pub touched: bool,
}

impl Slot {
    /// `q` as it opens. `free`: the pointer may stand on the assistant's pick.
    fn new(q: &DialogQuestion, free: bool) -> Slot {
        let picks = |n: &usize| q.pick.contains(n) && may_stand(q, *n);
        // Asking for what there is to look at doesn't wait for a look.
        let free = (free || q.pick.iter().any(|n| asks(q, *n))) && stands(q);
        let all = 0..q.options.len();
        Slot {
            at: match q.multi_select {
                true => Some(0),
                // It has only the text field.
                false if q.options.is_empty() => Some(0),
                false => q.pick.first().copied().filter(|n| free && picks(n)),
            },
            boxes: all.map(|n| q.multi_select && free && picks(&n)).collect(),
            q: q.clone(),
            words: Input::default(),
            touched: false,
        }
    }

    /// `q` with nothing picked.
    pub fn of(q: &DialogQuestion) -> Slot {
        Slot::new(q, false)
    }

    /// The row of the owner's own words.
    pub fn own(&self) -> usize {
        self.q.options.len()
    }

    pub fn typed(&self) -> Option<&str> {
        let t = self.words.text.trim();
        (!t.is_empty()).then_some(t)
    }

    /// The words are the answer, or part of it.
    pub fn own_words(&self) -> Option<&str> {
        let on = self.q.multi_select || self.at == Some(self.own());
        self.typed().filter(|_| on)
    }

    /// The words are a note to the option the pointer is on. Asking the session takes none.
    pub fn is_note(&self) -> bool {
        let on = |n: usize| n < self.own() && !asks(&self.q, n);
        !self.q.multi_select && self.at.is_some_and(on)
    }

    pub fn note(&self) -> Option<&str> {
        self.typed().filter(|_| self.is_note())
    }

    /// The options that go, from 0.
    pub fn picked(&self) -> Vec<usize> {
        if self.q.multi_select {
            let on = self.boxes.iter().enumerate();
            return on.filter(|(_, b)| **b).map(|(n, _)| n).collect();
        }
        self.at.filter(|n| *n < self.own()).into_iter().collect()
    }

    pub fn answered(&self) -> bool {
        !self.picked().is_empty() || self.own_words().is_some()
    }

    /// Whether the answer is the assistant's choice, no more and no less.
    pub fn as_marked(&self) -> bool {
        !self.q.pick.is_empty() && self.own_words().is_none() && self.picked() == self.marked()
    }

    /// What `tab` picks: the assistant's choice or, where it has none, what the session recommends.
    pub fn leans(&self) -> Vec<usize> {
        let marked = self.marked();
        if !marked.is_empty() {
            return marked;
        }
        let recommends = |n: &usize| self.q.options[*n].label.contains("(Recommended)");
        (0..self.own()).filter(recommends).collect()
    }

    /// The options that are the assistant's choice.
    pub fn marked(&self) -> Vec<usize> {
        let mut all = self.q.pick.clone();
        all.retain(|n| *n < self.own());
        all.sort_unstable();
        all
    }

    /// Whether what would go asks the session for what is missing, and is no answer.
    pub fn asks_first(&self) -> bool {
        let means = |n: usize| self.q.options[n].means;
        self.own_words().is_none()
            && (self.picked().iter()).any(|n| means(*n) == Some(OptionMeans::Ask))
    }

    pub fn answer(&self) -> Option<DialogAnswer> {
        self.answered().then(|| DialogAnswer {
            question: self.q.question.clone(),
            picked: (self.picked().iter())
                .map(|n| self.q.options[*n].label.clone())
                .collect(),
            words: self.own_words().map(str::to_owned),
            note: self.note().map(str::to_owned),
        })
    }

    pub fn header(&self) -> String {
        match self.q.header.trim() {
            "" => "Question".to_owned(),
            h => super::one_line(h),
        }
    }

    /// Take over what was given at `was`, the same question with other options: its words, and what
    /// the owner picked (`given`) where that is still there.
    fn follow(&mut self, was: Slot, given: bool) {
        if was.asks(&self.q) {
            let q = std::mem::take(&mut self.q);
            *self = Slot { q, ..was };
            return;
        }
        let place = |n: usize| {
            let label = was.q.options.get(n).map(|o| &o.label);
            self.q.options.iter().position(|o| Some(&o.label) == label)
        };
        if given && was.q.multi_select == self.q.multi_select {
            if self.q.multi_select {
                let on: Vec<usize> = was.picked().into_iter().filter_map(place).collect();
                self.boxes = (0..self.own()).map(|n| on.contains(&n)).collect();
                self.touched = was.touched;
            } else if let Some(at) = was.at {
                self.at = match at == was.own() {
                    true => Some(self.own()),
                    false => place(at),
                };
            }
        }
        self.words = was.words;
    }

    /// The same question with the same options, whatever is picked for it.
    fn asks(&self, q: &DialogQuestion) -> bool {
        let labels = |q: &DialogQuestion| -> Vec<String> {
            q.options.iter().map(|o| o.label.clone()).collect()
        };
        self.q.question == q.question
            && self.q.multi_select == q.multi_select
            && labels(&self.q) == labels(q)
    }
}

/// Whether option `n` of `q` may stand picked before the owner says so: never one that says that
/// they did something.
fn may_stand(q: &DialogQuestion, n: usize) -> bool {
    q.options
        .get(n)
        .is_some_and(|o| o.means != Some(OptionMeans::Done))
}

/// A dialog and what stands in it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Fill {
    pub item: Box<AItem>,
    pub of: Vec<Slot>,
    pub tab: Tab,
    /// The owner answered here. Without that it goes back to how it opens when the cursor leaves.
    pub given: bool,
    /// It was given earlier and the cursor came back by itself: `tab` takes it up.
    pub asleep: bool,
    /// It is not as the owner last saw it ([`App::dialog_changed`]).
    pub changed: bool,
    /// Words of the owner's for a question that is no longer asked: they go with nothing until the
    /// owner puts them in.
    pub aside: Vec<String>,
    /// Its job has a tab of its own ([`Tab::Job`]).
    pub job: bool,
    /// Its decision is no longer open: it is only read.
    pub past: bool,
    /// `esc` left the text field that the pointer is on: letters are commands.
    pub left: bool,
}

impl Fill {
    /// The dialog of `item` as it opens, on what needs the owner. `free`: as for [`Slot::new`].
    pub fn open(item: &AItem, questions: &[DialogQuestion], free: bool) -> Fill {
        let of: Vec<Slot> = questions.iter().map(|q| Slot::new(q, free)).collect();
        let mut f = Fill {
            item: Box::new(item.clone()),
            of,
            tab: Tab::Question(0),
            given: false,
            asleep: false,
            changed: false,
            aside: Vec::new(),
            job: false,
            past: false,
            left: false,
        };
        f.tab = match f.unanswered() {
            Some(n) => Tab::Question(n),
            None if f.several() => Tab::Submit,
            None => Tab::Question(0),
        };
        f
    }

    pub fn several(&self) -> bool {
        self.of.len() > 1
    }

    /// The first question without an answer.
    pub fn unanswered(&self) -> Option<usize> {
        self.of.iter().position(|s| !s.answered())
    }

    pub fn slot(&self) -> Option<&Slot> {
        match self.tab {
            Tab::Question(n) => self.of.get(n),
            Tab::Job | Tab::Submit => None,
        }
    }

    /// The pointer is on the text field and `esc` did not leave it: a letter is the next of the answer.
    pub fn in_field(&self) -> bool {
        self.on_own() && !(self.left || self.asleep)
    }

    /// The pointer is on the text field: a digit is text there, not a pick.
    pub fn on_own(&self) -> bool {
        !self.past && self.slot().is_some_and(|s| s.at == Some(s.own()))
    }

    pub fn slot_mut(&mut self) -> Option<&mut Slot> {
        match self.tab {
            Tab::Question(n) => self.of.get_mut(n),
            Tab::Job | Tab::Submit => None,
        }
    }

    pub fn answers(&self) -> Vec<DialogAnswer> {
        self.of.iter().filter_map(Slot::answer).collect()
    }

    /// The answers as one text, as the server writes them down.
    pub fn text(&self) -> String {
        let of = self.of.iter().map(|s| Question {
            question: s.q.question.clone(),
            header: Some(s.q.header.clone()),
            multi_select: s.q.multi_select,
            ..Question::default()
        });
        as_text(&of.collect::<Vec<_>>(), &self.answers())
    }

    pub fn has_words(&self) -> bool {
        self.words().next().is_some()
    }

    /// All of the owner's words, those that go with nothing too.
    pub fn words(&self) -> impl Iterator<Item = &str> {
        let typed = self.of.iter().filter_map(Slot::typed);
        typed.chain(self.aside.iter().map(String::as_str))
    }

    /// What of it goes with no answer: its words, at no answer, and those that were `aside`.
    /// `None` without any.
    fn left(&self, typed: bool) -> Option<Fill> {
        let mut f = self.clone();
        for s in &mut f.of {
            if !typed {
                s.words = Input::default();
            }
            s.at = s.at.filter(|_| s.q.multi_select || s.own() == 0);
            s.boxes.iter_mut().for_each(|b| *b = false);
        }
        f.given = false;
        f.has_words().then_some(f)
    }

    /// Whether something here is the owner's and not only how it opened.
    pub fn kept(&self) -> bool {
        self.given || self.has_words()
    }

    pub fn asks_first(&self) -> bool {
        self.of.iter().any(Slot::asks_first)
    }

    /// The tab `by` further on; `None` past either end.
    pub fn beside(&self, by: isize) -> Option<Tab> {
        let all: Vec<Tab> = (self.job.then_some(Tab::Job).into_iter())
            .chain((0..self.of.len()).map(Tab::Question))
            .chain(self.several().then_some(Tab::Submit))
            .collect();
        let at = all.iter().position(|t| *t == self.tab)?;
        all.get(at.checked_add_signed(by)?).copied()
    }

    /// After an answer to the open question: the next one that has none, else [`Tab::Submit`].
    fn go_on(&mut self) {
        let Tab::Question(at) = self.tab else {
            return;
        };
        if !self.several() {
            return;
        }
        let left = |n: &usize| !self.of[*n].answered();
        let next = (at + 1..self.of.len()).find(left);
        self.tab = match next.or_else(|| (0..at).find(left)) {
            Some(n) => Tab::Question(n),
            None => Tab::Submit,
        };
    }

    /// The pointer on the assistant's choice at every question without an answer or, where each has
    /// one, at every question; the owner's words stay, unsent. Whether it has one there.
    fn as_marked(&mut self) -> bool {
        let mut any = false;
        let open = |s: &Slot| !s.answered() && !s.leans().is_empty();
        let left = self.of.iter().any(open);
        for s in self.of.iter_mut().filter(|s| !left || open(s)) {
            let marked = s.leans();
            let marked: Vec<usize> = (marked.into_iter())
                .filter(|n| may_stand(&s.q, *n))
                .collect();
            if marked.is_empty() {
                continue;
            }
            any = true;
            if s.q.multi_select {
                s.boxes = (0..s.own()).map(|n| marked.contains(&n)).collect();
            } else {
                s.at = Some(marked[0]);
            }
        }
        any
    }

    /// Follow `questions` as they are now: what was given stays where the same is still asked, at
    /// the option with the same words. The words of a question that is gone are kept
    /// [`aside`](Fill::aside), but for those that are being written: their line stays open.
    fn fit(&mut self, item: &AItem, questions: &[DialogQuestion], (free, writing): (bool, bool)) {
        let same = self.of.len() == questions.len()
            && self.of.iter().zip(questions).all(|(s, q)| s.asks(q));
        *self.item = item.clone();
        if same {
            for (s, q) in self.of.iter_mut().zip(questions) {
                s.q = q.clone();
            }
            return;
        }
        let mut new = Fill::open(item, questions, free);
        let mut old: Vec<Option<Slot>> = self.of.drain(..).map(Some).collect();
        let mut tab = None;
        for (at, s) in new.of.iter_mut().enumerate() {
            let is = |o: &Option<Slot>| o.as_ref().is_some_and(|o| o.q.question == s.q.question);
            let Some(n) = old.iter().position(is) else {
                continue;
            };
            if let Some(o) = old[n].take() {
                s.follow(o, self.given);
            }
            if self.tab == Tab::Question(n) {
                tab = Some(Tab::Question(at));
                // The option that a note was for is gone: what is written goes on as an own answer.
                if writing && s.at.is_none() {
                    s.at = Some(s.own());
                }
            }
        }
        new.aside = std::mem::take(&mut self.aside);
        let at = match self.tab {
            Tab::Question(n) if writing => Some(n),
            _ => None,
        };
        for (n, o) in old.into_iter().enumerate() {
            let Some(o) = o.filter(|o| at == Some(n) || o.typed().is_some()) else {
                continue;
            };
            // Where each has words already, those of one are kept.
            let free = new.of.iter().position(|s| s.typed().is_none());
            let last = new.of.len().checked_sub(1);
            let to = free.or(last.map(|l| n.min(l)));
            match to.filter(|_| at == Some(n)) {
                Some(to) => {
                    let s = &mut new.of[to];
                    new.aside.extend(s.typed().map(str::to_owned));
                    s.words = o.words;
                    s.at = s.at.or(Some(s.own()));
                    tab = Some(Tab::Question(to));
                }
                None => new.aside.extend(o.typed().map(str::to_owned)),
            }
        }
        new.tab = tab.unwrap_or(new.tab);
        new.given = self.given;
        new.asleep = self.asleep;
        new.left = self.left;
        *self = new;
    }
}

/// What the owner saw of a dialog: the message, its questions, options and picks, and whether a pick
/// may stand.
/// What `enter` sends is never anything else.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Saw {
    of: Vec<DialogQuestion>,
    free: bool,
    /// The session's message above them.
    said: Option<Message>,
    /// The steps of a job.
    steps: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Message {
    /// Of which question it is, and when it was written.
    of: String,
    at: Option<u64>,
    /// Once it was fetched.
    text: Option<String>,
}

/// All that `q` says to the owner.
fn words_of(q: &DialogQuestion) -> impl Iterator<Item = &str> {
    let options = q.options.iter();
    let options = options.flat_map(|o| [Some(o.label.as_str()), o.description.as_deref()]);
    let all = options.flatten().chain([q.question.as_str()]);
    all.chain(q.why.as_deref())
}

/// Whether the message `is` another than `was`. One not fetched yet goes by its time, and by the
/// question it is of where it has none.
fn another_message(was: &Option<Message>, is: &Option<Message>) -> bool {
    let (Some(was), Some(is)) = (was, is) else {
        return was.is_some() != is.is_some();
    };
    match (&was.text, &is.text) {
        (Some(was), Some(is)) => was != is,
        _ => was.at != is.at || (is.at.is_none() && was.of != is.of),
    }
}

/// `q` with only what decides an answer.
fn deciding(q: DialogQuestion) -> DialogQuestion {
    DialogQuestion {
        basis: is_guess(&q).then_some(PickBasis::Guess),
        question: q.question,
        multi_select: q.multi_select,
        options: q.options,
        pick: q.pick,
        lasting: q.lasting,
        ..DialogQuestion::default()
    }
}

impl State {
    /// The question whose words are written, while they are.
    pub(super) fn dialog_writes(&self) -> Option<(i64, &Slot)> {
        let Some(Field::Dialog(id)) = self.field else {
            return None;
        };
        Some((id, self.fills.get(&id)?.slot()?))
    }

    /// The cursor leaves the dialog of `id`: only what the owner gave there is kept.
    pub(super) fn dialog_left(&mut self, id: i64) {
        self.fills.retain(|k, f| *k != id || f.kept());
    }

    /// The cursor is on `id`. `landed`: by itself.
    pub(super) fn dialog_landed(&mut self, id: i64, landed: bool) {
        if let Some(f) = self.fills.get_mut(&id) {
            f.asleep = landed;
        }
    }
}

impl App {
    /// Whether decision `i` waits for an answer that can be given here.
    fn dialog_open(&self, i: &AItem) -> bool {
        let st = &self.assistant;
        i.id > 0
            && i.resolution.is_none()
            // One that closed has only what was given to it.
            && (st.overview.is_none() || st.listed(i.id).is_some_and(|i| i.resolution.is_none()))
            && !SENT_KINDS.contains(&i.kind.as_str())
            && !st.taken(i.id)
            && !st.returned.get(&i.id).is_some_and(|r| r.more)
    }

    /// What there is to see of the dialog of `i` now.
    pub(super) fn dialog_shows(&self, i: &AItem) -> Option<Saw> {
        self.dialog_open(i).then(|| Saw {
            of: self.dialog_of(i).into_iter().map(deciding).collect(),
            free: self.dialog_free(i),
            said: i.asked.as_deref().map(|a| Message {
                of: i.fingerprint.clone(),
                at: a.at,
                text: (!a.short).then(|| a.text.trim().to_owned()),
            }),
            steps: job::deciding(i),
        })
    }

    /// The message of item `id` came: that the owner saw its question without it is no change.
    pub(super) fn dialog_message_seen(&mut self, id: i64) {
        let Some((of, asked)) = self.assistant.whole.get(&id) else {
            return;
        };
        let (of, at, text) = (of.clone(), asked.at, asked.text.trim().to_owned());
        let shown = self.assistant.shown.get_mut(&id);
        let said = shown.and_then(|s| s.said.as_mut());
        if let Some(m) = said.filter(|m| m.text.is_none() && m.of == of && m.at == at) {
            m.text = Some(text);
        }
    }

    /// The cursor came to a decision: what it shows is what the owner sees. Not what changed since.
    pub(super) fn dialog_first_seen(&mut self) {
        let Some(i) = self.assistant.card_item() else {
            return;
        };
        if !self.assistant.shown.contains_key(&i.id) {
            let shows = self.dialog_shows(&i);
            self.assistant.shown.extend(shows.map(|s| (i.id, s)));
        }
    }

    /// Whether the dialog of `i` is another than the owner last saw, in anything that decides an
    /// answer. A look of the owner's own, which lets a pick stand, is no change.
    fn dialog_changed(&self, i: &AItem) -> bool {
        let st = &self.assistant;
        let Some((was, is)) = st.shown.get(&i.id).zip(self.dialog_shows(i)) else {
            return false;
        };
        let own = st.looked.get(&i.id).is_some_and(|l| l.at.is_some());
        was.of != is.of
            || another_message(&was.said, &is.said)
            || was.steps != is.steps
            || (is.free && !was.free && !own)
    }

    /// The paths in the dialog of `i` that were not there when the owner last saw it.
    fn changed_paths(&self, i: &AItem) -> Vec<String> {
        let was = self.assistant.shown.get(&i.id);
        let Some((was, is)) = was.zip(self.dialog_shows(i)) else {
            return Vec::new();
        };
        let was = Names::paths(was.of.iter().flat_map(words_of));
        let mut is = Names::paths(is.of.iter().flat_map(words_of));
        is.retain(|p| !was.contains(p));
        is
    }

    /// The paths of `f` that show whole, as they changed.
    fn dialog_news(&self, i: &AItem, f: &Fill) -> Vec<String> {
        match f.changed {
            true => self.changed_paths(i),
            false => self.assistant.news.get(&i.id).cloned().unwrap_or_default(),
        }
    }

    /// `enter` on a dialog that changed: this one is only a look.
    pub(super) fn dialog_look_again(&mut self, i: &AItem, now: Instant) {
        let shows = self.dialog_shows(i);
        let news = self.changed_paths(i);
        self.assistant.news.insert(i.id, news);
        self.assistant.shown.extend(shows.map(|s| (i.id, s)));
        self.set_status("what it asks changed: look again", false, now);
    }

    /// The questions of decision `i`, when it is drawn and answered as a dialog. A job that was put
    /// off is only asked whether it is done.
    pub(super) fn dialog_of(&self, i: &AItem) -> Vec<DialogQuestion> {
        match self.dialog_open(i) {
            true => self.dialog_questions(i),
            false => Vec::new(),
        }
    }

    /// The questions of `i`, open or not.
    fn dialog_questions(&self, i: &AItem) -> Vec<DialogQuestion> {
        let st = &self.assistant;
        let mut all = match i.brief.as_deref() {
            Some(b) if !b.dialog.is_empty() => b.dialog.clone(),
            _ if self.dialog_makes(i) => {
                let card = st.card.as_ref().filter(|c| c.id == i.id);
                made::made(i, item_peek(i, card.and_then(|c| c.peek.as_ref())))
            }
            _ => Vec::new(),
        };
        self.dialog_owes(i, &mut all);
        let done = |o: &DialogOption| o.means == Some(OptionMeans::Done);
        for q in all.iter_mut().filter(|_| i.later.is_some()) {
            if q.options.iter().any(done) {
                q.options.retain(done);
                q.pick.clear();
            }
        }
        all
    }

    /// Whether `i` has a dialog made here: its server gives one where the assistant read it. A
    /// permission prompt is answered in the session.
    fn dialog_makes(&self, i: &AItem) -> bool {
        let known = &self.snap.server_capabilities;
        i.stall != "permission"
            && known
                .iter()
                .any(|c| c == server_capability::ASSISTANT_DIALOG)
    }

    /// The option that asks the session for what `i` lacks, while that can be done, and only then.
    fn dialog_owes(&self, i: &AItem, all: &mut [DialogQuestion]) {
        let owed = self.owed(i);
        let offered = owed.filter(|o| o.stage == Stage::Offered);
        let asks = |o: &DialogOption| o.means == Some(OptionMeans::Ask);
        let Some(o) = offered else {
            // Asked already, or it can't be.
            for q in all.iter_mut().filter(|q| q.options.iter().any(asks)) {
                q.options.retain(|o| !asks(o));
                let left = q.options.len();
                if q.pick.iter().any(|n| *n >= left) {
                    q.pick.clear();
                    q.why = None;
                }
            }
            return;
        };
        let [q] = all else {
            return;
        };
        if q.multi_select || q.options.iter().any(asks) {
            return;
        }
        let what = ask::listed(&o.missing);
        q.options.push(DialogOption {
            label: format!("Ask it for {what} first"),
            description: Some("I send that; this stays here until it answers.".into()),
            means: Some(OptionMeans::Ask),
        });
        // What may stand elsewhere is looked for there first.
        if q.pick.is_empty() && !o.option {
            q.pick = vec![q.options.len() - 1];
            q.basis = None;
            let what = match what.rsplit_once(" and ") {
                Some((all, last)) if o.missing.len() > 1 => format!("{all} or {last}"),
                _ => what,
            };
            q.why = Some(format!("I couldn't find {what}."));
        }
    }

    /// The dialog of `i` with `questions` as it opens.
    fn dialog_opens(&self, i: &AItem, questions: &[DialogQuestion]) -> Fill {
        let mut f = Fill::open(i, questions, self.dialog_free(i));
        f.job = self.job_apart(i, &f);
        if f.job && !self.job_seen(i) {
            f.tab = Tab::Job;
        }
        f
    }

    /// Whether the owner was at the steps of the job of `i`, and when.
    fn job_seen(&self, i: &AItem) -> bool {
        self.job_seen_at(i).is_some()
    }

    fn job_seen_at(&self, i: &AItem) -> Option<u64> {
        i.job_seen_at
            .or(self.assistant.jobs_seen.get(&i.id).copied())
    }

    /// The owner was at the steps of the job of `i`.
    fn job_saw(&mut self, i: &AItem) {
        if self.job_seen(i) || i.brief.as_deref().is_none_or(|b| b.todo.is_empty()) {
            return;
        }
        let at = self.wall_ms();
        self.assistant.jobs_seen.insert(i.id, at);
        self.assistant.saw.push((i.id, true));
    }

    /// Whether the assistant's pick may stand at `i` already: not while there is something to look
    /// at first.
    pub(super) fn dialog_free(&self, i: &AItem) -> bool {
        let first = i.brief.as_deref().and_then(|b| b.look_first.as_deref());
        first.is_none_or(|l| l.trim().is_empty()) || self.has_looked(i)
    }

    /// Whether the owner opened what there is to look at, here or in another view.
    pub(super) fn has_looked(&self, i: &AItem) -> bool {
        let here = self.assistant.looked.get(&i.id);
        i.looked_at.is_some() || here.is_some_and(|l| l.at.is_some())
    }

    /// The dialog of `i` as it stands; `None` for a decision that has none.
    pub(super) fn dialog_fill(&self, i: &AItem) -> Option<Fill> {
        let _still = once::still();
        let reads_on = self.assistant.reads_on.get();
        once::of_item("fill", i, reads_on, || self.dialog_stands(i))
    }

    fn dialog_stands(&self, i: &AItem) -> Option<Fill> {
        let questions = self.dialog_of(i);
        if questions.is_empty() {
            return None;
        }
        let changed = self.dialog_changed(i);
        let Some(mut f) = self.assistant.fills.get(&i.id).cloned() else {
            let mut f = self.dialog_opens(i, &questions);
            f.changed = changed;
            return Some(f);
        };
        let writing = self.assistant.field == Some(Field::Dialog(i.id));
        f.fit(i, &questions, (self.dialog_free(i), writing));
        f.changed = changed;
        f.job = self.job_apart(i, &f);
        if f.tab == Tab::Job && !f.job {
            f.tab = Tab::Question(0);
        }
        Some(f)
    }

    /// The dialog of a decision that is no longer open, to read: what was given to it, where that came
    /// back, and else as it was asked.
    pub(super) fn dialog_past(&self, i: &AItem) -> Option<Fill> {
        let st = &self.assistant;
        let back = st.returned.get(&i.id);
        let sent = SENT_KINDS.contains(&i.kind.as_str());
        if i.id <= 0 || self.dialog_open(i) || st.taken(i.id) || sent {
            return None;
        }
        // What was taken up may be other words by now.
        let given = back.filter(|_| st.waiting(i.id).is_some());
        let mut f = match given.and_then(|r| r.words.fill.as_deref()) {
            Some(f) => f.clone(),
            None => {
                let all = self.dialog_questions(i);
                let of = all.iter().map(Slot::of).collect();
                Fill {
                    of,
                    ..Fill::open(i, &[], false)
                }
            }
        };
        f.job = false;
        f.past = true;
        f.tab = Tab::Question(0);
        (!f.of.is_empty()).then_some(f)
    }

    /// The decision under the cursor, where it is no longer open and has a dialog to read.
    pub(super) fn past_here(&self) -> Option<AItem> {
        let i = self.page_item(self.assistant.here()?)?;
        self.dialog_past(&i).is_some().then_some(i)
    }

    /// The open decision with its dialog.
    pub(super) fn dialog_here(&self) -> Option<(AItem, Fill)> {
        let i = self.assistant.card_item()?;
        let f = self.dialog_fill(&i)?;
        Some((i, f))
    }

    pub(super) fn dialog_put(&mut self, f: Fill) {
        self.assistant.fills.insert(f.item.id, f);
    }

    /// What sending `f` as it stands does.
    pub(super) fn dialog_asks(&self, i: &AItem, f: &Fill) -> Option<Asks> {
        let card = self.assistant.card.as_ref().filter(|c| c.id == i.id);
        let peek = item_peek(i, card.and_then(|c| c.peek.as_ref()));
        let prs = self.prs_of(i);
        let said: Vec<(&Slot, String)> = (f.of.iter())
            .map(|s| {
                let labels = s.picked().into_iter();
                let labels = labels.map(|n| crate::fleet::guess::plain(&s.q.options[n].label));
                let said = labels.collect::<Vec<_>>().join(", ");
                // The owner's own words are what goes, else.
                let own = s.own_words().filter(|_| said.is_empty());
                (s, own.map_or(said, str::to_owned))
            })
            .filter(|(_, said)| !said.is_empty())
            .collect();
        let units: Vec<Unit> = (said.iter())
            .map(|(s, said)| Unit {
                label: &s.q.header,
                asked: vec![s.q.header.as_str(), s.q.question.as_str()],
                reply: said,
                prs: &prs,
            })
            .collect();
        // Neither its brief nor the options that don't go say what this does.
        let asks = brief::asks_of(i, peek, &units, (false, !f.several()));
        // One that lasts, whose act has no name here, is said all the same.
        let lasts = said.iter().zip(&units).filter(|((s, _), u)| {
            let kept = [OptionMeans::Ask, OptionMeans::Later].map(Some);
            let mut on = s.picked().into_iter();
            // Told on the way to the question, it is only mentioned; but a yes may be to it.
            let told = once_on_the_way(&s.q) && !guess::bare_yes(u.reply);
            s.q.lasting
                && !told
                && on.any(|n| !kept.contains(&s.q.options[n].means))
                && !u.is_named()
        });
        let marked = |s: &Slot| s.picked().iter().any(|n| s.marked().contains(n));
        let does = lasts.map(|((s, _), _)| marked(s)).max();
        match does {
            Some(sure) => Some(asks.unwrap_or_default().lasting(sure)),
            None => asks,
        }
    }

    /// What the assistant would answer to the one question of `f`, and whether it guesses.
    pub(super) fn dialog_pick(f: &Fill) -> Option<(bool, String)> {
        let [s] = &f.of[..] else {
            return None;
        };
        let label = &s.q.options.get(*s.marked().first()?)?.label;
        Some((is_guess(&s.q), as_written(&Linker::default().shown(label))))
    }

    /// What a decision the cursor is not on says of its dialog; `None` where the answer it is
    /// filled in with says it.
    pub(super) fn dialog_closed(&self, i: &AItem, f: &Fill) -> Option<String> {
        let n = f.of.len();
        if i.unread.is_some() {
            return Some("not read yet".into());
        }
        if let Some(b) = i.brief.as_deref().filter(|b| b.job == Some(true)) {
            let open = b.todo.iter().filter(|s| s.open).count();
            let extra = b.passages.iter().flat_map(|p| &p.lines);
            let all = b.todo.len() + extra.filter(|l| l.extra).count();
            let what = match b.todo.iter().all(|s| s.value.is_some() || s.open) {
                true => "value",
                false => "step",
            };
            let s = if all == 1 { "" } else { "s" };
            let how = match (all, self.job_seen_at(i)) {
                (0, _) => "no steps found".to_owned(),
                (_, Some(at)) => format!("seen {}", clock(at)),
                (n, _) if open > 0 => format!("{n} {what}{s}, {open} not settled"),
                (n, _) => format!("{n} {what}{s}"),
            };
            return Some(format!("a job for you · {how}"));
        }
        if !self.dialog_free(i) {
            return Some(match (n, f.of.first().map_or(0, Slot::own)) {
                (1, 0) => "look first".into(),
                (1, 1) => "look first · 1 option".into(),
                (1, o) => format!("look first · {o} options"),
                _ => format!("look first · {n} questions"),
            });
        }
        if n < 2 {
            // Several picks together are no one answer, which the line has else.
            let s = f.of.first().filter(|s| s.q.multi_select)?;
            let picks = s.marked().into_iter();
            let picks = picks.filter_map(|n| s.q.options.get(n));
            let picks: Vec<&str> = picks.map(|o| o.label.as_str()).collect();
            let who = if is_guess(&s.q) { "guess" } else { "I'd say" };
            return (!picks.is_empty()).then(|| format!("{who} \"{}\"", picks.join(", ")));
        }
        Some(match f.of.iter().filter(|s| !s.answered()).count() {
            0 => format!("{n} questions, all filled in"),
            1 => format!("{n} questions, 1 needs you"),
            of => format!("{n} questions, {of} need you"),
        })
    }

    /// Whether `enter` is still ignored after the cursor came here by itself.
    pub(super) fn dialog_waits(&self, now: Instant) -> bool {
        (self.assistant.arrived).is_some_and(|t| now < t) || self.message_waits()
    }

    /// Whether the message of the open decision is not here yet: nothing goes without it.
    pub(super) fn message_waits(&self) -> bool {
        let i = self.assistant.card_item();
        i.is_some_and(|i| self.assistant.reads(&i) == Reads::Waits)
    }

    // -- the keys --

    /// A key on the open dialog; `None` where it has nothing to do with it. `card`: it is on the
    /// card, over the page.
    pub(super) fn dialog_key(&mut self, key: KeyEvent, now: Instant) -> Option<Action> {
        self.field_lets_go(key);
        if let Some(Field::Dialog(id)) = self.assistant.field {
            return Some(self.dialog_type(id, key, now));
        }
        if self.assistant.writing() || (self.help && key.code == KeyCode::Esc) {
            return None;
        }
        let (i, mut f) = self.dialog_here()?;
        let plain = key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT;
        let typing = f.in_field();
        // `30 days` is no pick of the third, whatever `esc` left.
        if f.on_own() && plain {
            match key.code {
                KeyCode::Char(c) if c != ' ' && (typing || c.is_ascii_digit()) => {
                    self.assistant.arrived = None;
                    f.given = true;
                    f.asleep = false;
                    if let Some(s) = f.slot_mut() {
                        // After what is there already.
                        s.words.cursor = s.words.text.chars().count();
                    }
                    self.dialog_put(f);
                    self.dialog_write(i.id);
                    return Some(self.dialog_type(i.id, key, now));
                }
                KeyCode::Esc if typing => {
                    f.left = true;
                    self.dialog_put(f);
                    self.part_seen();
                    return Some(Action::None);
                }
                _ => {}
            }
        }
        let key = match key.code {
            KeyCode::Char('r') => KeyEvent::new(KeyCode::Char(' '), key.modifiers),
            _ => key,
        };
        if !(key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) {
            // Those that answer do so plainly, or not at all.
            let answers = match key.code {
                KeyCode::Char(c) => c == ' ' || c.is_ascii_digit(),
                code => [
                    KeyCode::Enter,
                    KeyCode::Tab,
                    KeyCode::BackTab,
                    KeyCode::Backspace,
                ]
                .contains(&code),
            };
            return answers.then_some(Action::None);
        }
        if key.code != KeyCode::Enter {
            // Seen: what it does now is the owner's own doing.
            self.assistant.arrived = None;
        }
        let was = f.clone();
        if f.tab == Tab::Job {
            // It has nothing to pick: what would, opens the question.
            let step = match key.code {
                KeyCode::Up => Some(-1),
                KeyCode::Down => Some(1),
                KeyCode::Right | KeyCode::Enter | KeyCode::Tab => None,
                KeyCode::Char(c) if c == ' ' || c.is_ascii_digit() => None,
                _ => Some(0),
            };
            match step {
                None => {
                    self.job_saw(&i);
                    f.tab = f.unanswered().map_or(Tab::Question(0), Tab::Question);
                    self.dialog_put(f);
                    self.part_seen();
                    // The same key does something there.
                    self.assistant
                        .pause(now, "its question: press again to answer it");
                    return Some(Action::None);
                }
                Some(0) => {}
                Some(by) => {
                    if !self.page_scroll(by, false, now) {
                        self.page_move(by);
                    }
                    return Some(Action::None);
                }
            }
        } else if !f.job {
            // Its steps stand above the question.
            self.job_saw(&i);
        }
        let own = f.slot().map(Slot::own);
        match key.code {
            KeyCode::Up | KeyCode::Down => {
                let down = key.code == KeyCode::Down;
                let to = own.and_then(|own| {
                    let at = f.slot()?.at;
                    match (at, down) {
                        (None, true) => Some(0),
                        (Some(n), true) => (n < own).then_some(n + 1),
                        (at, false) => at?.checked_sub(1),
                    }
                });
                let Some(to) = to else {
                    self.page_move(if down { 1 } else { -1 });
                    return Some(Action::None);
                };
                if let Some(s) = f.slot_mut() {
                    s.at = Some(to);
                }
            }
            KeyCode::Left | KeyCode::Right => {
                // Past either end: back, or the card.
                f.tab = f.beside(if key.code == KeyCode::Left { -1 } else { 1 })?;
            }
            KeyCode::Tab => {
                if f.asleep {
                    f.asleep = false;
                } else if f.as_marked() {
                    f.given = true;
                    if f.several() {
                        f.tab = f.unanswered().map_or(Tab::Submit, Tab::Question);
                    }
                } else {
                    let text = match f.slot().map_or(0, Slot::own) {
                        n if n == 0 || f.on_own() => {
                            "I have no pick here: type your answer".to_owned()
                        }
                        n => format!("I have no pick here: 1-{n} picks, {} to type", n + 1),
                    };
                    self.set_status(text, false, now);
                    return Some(Action::None);
                }
            }
            KeyCode::Char(c @ '1'..='9') => {
                let n = c as usize - '1' as usize;
                let Some(own) = own else {
                    // Every answer is a row there, and its number opens it.
                    if n < f.of.len() {
                        f.tab = Tab::Question(n);
                        self.dialog_put(f);
                        self.part_seen();
                    }
                    return Some(Action::None);
                };
                if n > own {
                    return Some(Action::None);
                }
                f.given = true;
                f.asleep = false;
                let s = f.slot_mut()?;
                s.at = Some(n);
                if n == own {
                    self.dialog_put(f);
                    self.dialog_write(i.id);
                    return Some(Action::None);
                }
                if s.q.multi_select {
                    s.boxes[n] = !s.boxes[n];
                    s.touched = true;
                } else {
                    f.go_on();
                }
            }
            KeyCode::Char(' ') => {
                let Some(s) = f.slot_mut() else {
                    self.set_status("1-9 opens a question to change it", false, now);
                    return Some(Action::None);
                };
                let own = s.own();
                match s.at {
                    Some(n) if s.q.multi_select && n < own => {
                        s.boxes[n] = !s.boxes[n];
                        s.touched = true;
                        f.given = true;
                    }
                    Some(n) if n < own && !s.is_note() => {
                        let text = format!("asking takes no note: {} to type an answer", own + 1);
                        self.set_status(text, false, now);
                        return Some(Action::None);
                    }
                    _ => {
                        s.at = s.at.or(Some(own));
                        f.given = true;
                        f.asleep = false;
                        self.dialog_put(f);
                        self.dialog_write(i.id);
                        return Some(Action::None);
                    }
                }
                f.asleep = false;
            }
            KeyCode::Esc => {
                let mut open = self.dialog_opens(&i, &self.dialog_of(&i));
                for (s, was) in open.of.iter_mut().zip(&f.of) {
                    s.words = was.words.clone();
                }
                open.aside.clone_from(&f.aside);
                // As it opened already: back to the projects.
                let as_opened = |f: &Fill| -> Vec<(Option<usize>, Vec<bool>)> {
                    let of = f.of.iter();
                    of.map(|s| (s.at, s.boxes.clone())).collect()
                };
                if as_opened(&open) == as_opened(&f) && open.tab == f.tab {
                    return None;
                }
                self.assistant.fills.remove(&i.id);
                self.assistant.returned.remove(&i.id);
                if open.has_words() {
                    self.dialog_put(open);
                }
                self.part_seen();
                return Some(Action::None);
            }
            KeyCode::Enter => return Some(self.dialog_enter(i, f, now)),
            // It has nothing to go back to here.
            KeyCode::Backspace | KeyCode::BackTab => return Some(Action::None),
            KeyCode::Char(c) if !c.is_ascii_alphabetic() && !matches!(c, '/' | '?') => {
                return Some(Action::None);
            }
            _ => return None,
        }
        if f != was {
            f.asleep = false;
            let on = |f: &Fill| (f.tab, f.slot().and_then(|s| s.at));
            f.left &= on(&f) == on(&was);
            self.dialog_put(f);
        }
        self.part_seen();
        Some(Action::None)
    }

    /// The page follows the pointer again.
    pub(super) fn part_seen(&mut self) {
        self.drop_notice();
        self.page_follow();
        self.card_follow();
    }

    /// The card scrolls to what the pointer is on, where that is out of sight.
    fn card_follow(&mut self) {
        if !self.assistant.card_open() || self.page == 0 {
            return;
        }
        let rows = self.page + 1;
        let card = self.assistant_card_lines(self.width as usize, self.page, self.wall_ms());
        let Some((at, _)) = card.keep.filter(|_| card.len() > rows) else {
            return;
        };
        let sights = self.card_sights(&card);
        let scroll = self.assistant.card_at(&card, rows);
        if sights.at(scroll).contains(&at) {
            return;
        }
        // With what stands before it, where there is room.
        let led: Vec<usize> = (at.saturating_sub(2)..=at).collect();
        let to = match sights.at(0).contains(&at) {
            true => Some(0),
            false => (sights.last(led[0], &led)).or_else(|| sights.last(at, &[at])),
        };
        if let Some(to) = to {
            self.card_to(to);
        }
    }

    /// Write at the open question: own words, or a note.
    fn dialog_write(&mut self, id: i64) {
        self.help = false;
        if let Some(f) = self.assistant.fills.get_mut(&id) {
            f.left = false;
        }
        self.assistant.field = Some(Field::Dialog(id));
        self.fresh_completions();
        self.part_seen();
    }

    /// A paste, or an image, with nothing being written: it goes where the pointer is.
    pub(super) fn dialog_paste(&mut self) -> bool {
        let Some((i, mut f)) = self.dialog_here() else {
            return false;
        };
        f.asleep = false;
        f.given = true;
        if matches!(f.tab, Tab::Job | Tab::Submit) {
            f.tab = Tab::Question(0);
        }
        if let Some(s) = f.slot_mut() {
            if !s.is_note() {
                s.at = Some(s.own());
            }
        }
        self.dialog_put(f);
        self.dialog_write(i.id);
        true
    }

    /// An own answer that has nothing in it yet keeps no key that moves: the writing ends there.
    fn field_lets_go(&mut self, key: KeyEvent) {
        let Some((_, s)) = self.assistant.dialog_writes() else {
            return;
        };
        let moves = matches!(
            key.code,
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Tab
        );
        let empty = s.at == Some(s.own()) && s.words.text.is_empty();
        if moves && empty && key.modifiers.is_empty() && self.suggestions().is_empty() {
            self.assistant.stop_writing();
        }
    }

    /// Whether a letter is text where the cursor is, with nothing being written yet.
    pub(in crate::fleet::view) fn in_field(&self) -> bool {
        let st = &self.assistant;
        !st.writing() && !st.confirming() && self.dialog_here().is_some_and(|(_, f)| f.in_field())
    }

    /// A key while words are written at a question: every other one is text.
    fn dialog_type(&mut self, id: i64, key: KeyEvent, now: Instant) -> Action {
        if let Some(a) = self.newline_or_paste(key) {
            self.part_seen();
            return a;
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        let slot = |app: &App| app.assistant.fills.get(&id).and_then(|f| f.slot().cloned());
        match key.code {
            KeyCode::Esc => {
                self.assistant.stop_writing();
                if let Some(f) = self.assistant.fills.get_mut(&id) {
                    f.left = true;
                }
            }
            KeyCode::Tab | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {}
            KeyCode::Up => {
                // To the options: what is written becomes the note of the last one, as in the tool.
                self.assistant.stop_writing();
                if let Some(s) = (self.assistant.fills.get_mut(&id)).and_then(Fill::slot_mut) {
                    if s.at == Some(s.own()) && s.own() > 0 {
                        s.at = s.own().checked_sub(1);
                    }
                }
            }
            KeyCode::Backspace
                if key.modifiers.is_empty()
                    && slot(self).is_some_and(|s| s.is_note() && s.words.cursor == 0) =>
            {
                // No note any more, but the answer.
                if let Some(s) = (self.assistant.fills.get_mut(&id)).and_then(Fill::slot_mut) {
                    s.at = Some(s.own());
                }
            }
            KeyCode::Char('y')
                if key.modifiers.contains(KeyModifiers::CONTROL) && self.dialog_yank() =>
            {
                self.part_seen();
            }
            KeyCode::Enter => {
                let empty = slot(self).is_none_or(|s| s.typed().is_none());
                self.assistant.stop_writing();
                if empty {
                    self.set_status("nothing written: press again", false, now);
                    self.assistant
                        .pause(now, "nothing written there: press again");
                    return Action::None;
                }
                let Some((i, mut f)) = self.dialog_here() else {
                    let text = "no longer open, nothing sent: o opens the session";
                    self.set_status(text, true, now);
                    return Action::None;
                };
                if f.asleep || f.changed {
                    // An answer came back beside these words, or they are for another question.
                    return self.dialog_enter(i, f, now);
                }
                f.given = true;
                if f.unanswered().is_some() {
                    f.go_on();
                    self.dialog_put(f);
                    let why = "the next question: press again to go on";
                    self.assistant.pause(now, why);
                    return Action::None;
                }
                return self.dialog_enter(i, f, now);
            }
            _ => {
                let a = self.edit_key(key).unwrap_or(Action::None);
                self.part_seen();
                return a;
            }
        }
        Action::None
    }

    /// `ctrl+c`: the words of the open question go, else what was picked. Whether there was any.
    pub(super) fn dialog_clear(&mut self) -> bool {
        let Some((i, mut f)) = self.dialog_here() else {
            return false;
        };
        let words = |s: &Slot| s.typed().is_some();
        let at = match f.tab {
            Tab::Question(n) if words(&f.of[n]) || self.assistant.writing() => Some(n),
            _ => f.of.iter().rposition(words),
        };
        if at.is_none() && f.aside.pop().is_some() {
            self.dialog_put(f);
            return true;
        }
        match at {
            Some(n) => {
                f.tab = Tab::Question(n);
                f.of[n].words.clear();
                self.dialog_put(f);
                true
            }
            None if f.given => {
                self.assistant.fills.remove(&i.id);
                true
            }
            None => false,
        }
    }

    /// `enter`: send every answer, held for a few seconds first; with a question open, that one.
    fn dialog_enter(&mut self, i: AItem, mut f: Fill, now: Instant) -> Action {
        if self.enter_too_soon(now) {
            return Action::None;
        }
        if let Some(until) = self.assistant.arrived.filter(|t| now < *t) {
            // One that is held down never gets through.
            self.assistant.arrived = Some(until.max(now + super::REPEAT_GAP));
            return Action::None;
        }
        if f.asleep {
            self.set_status("tab takes up what you gave here", false, now);
            return Action::None;
        }
        if f.changed {
            self.dialog_look_again(&i, now);
            if f.kept() {
                self.dialog_put(f);
            }
            self.page_follow();
            return Action::None;
        }
        if let Some(n) = f.unanswered() {
            let own = f.of[n].own();
            f.tab = Tab::Question(n);
            let text = match (own, f.of[n].q.multi_select) {
                (0, _) => "nothing written yet: type your answer".to_owned(),
                (_, true) => format!("tick one: 1-{own}, or {} to type", own + 1),
                _ => format!("pick one: 1-{own}, or {} to type", own + 1),
            };
            self.dialog_put(f);
            self.part_seen();
            self.set_status(text, false, now);
            return Action::None;
        }
        if f.several() && f.tab != Tab::Submit {
            // On the card it reads on: this one, then the next that was not read.
            if self.reads_here(f.tab) {
                self.read_on(f.tab, now);
                return Action::None;
            }
            // All of them go: they are looked at together.
            f.tab = Tab::Submit;
            self.dialog_put(f);
            if let Some(next) = self.next_unread() {
                self.read_on(next, now);
                return Action::None;
            }
            self.part_seen();
            return Action::None;
        }
        if self.message_waits() {
            self.set_status("its message isn't here yet: enter when it is", false, now);
            return Action::None;
        }
        if !self.gate(now) {
            return Action::None;
        }
        if f.asks_first() {
            self.dialog_ask(i, f, now);
            return Action::None;
        }
        let refused = self.assistant.returned.get(&i.id).filter(|r| r.force);
        if let Some(refused) = refused {
            let confirm = super::Confirm {
                id: i.id,
                label: i.name.clone(),
                text: f.text(),
                reason: refused.reason.clone(),
            };
            self.dialog_put(f);
            self.assistant.confirm = Some(confirm);
            if let Some(c) = self.assistant.card.as_mut() {
                c.full = false;
            }
            self.page_follow();
            return Action::None;
        }
        self.dialog_hold(i, f, None, now);
        Action::None
    }

    /// Have the session asked for what is missing: the item's own way, never as an answer.
    fn dialog_ask(&mut self, i: AItem, f: Fill, now: Instant) {
        let ask = i.ask.as_deref().filter(|a| a.state == "offered");
        let Some(missing) = ask.map(|a| a.missing.clone()) else {
            self.set_status("it can't be asked now: pick or type an answer", true, now);
            return;
        };
        let id = i.id;
        let mut r = Reply::new(i.clone(), &[]);
        r.ask = Some(missing);
        self.assistant.fills.remove(&id);
        // It takes no words with it.
        self.assistant.fills.extend(f.left(true).map(|f| (id, f)));
        self.assistant.replies.insert(id, r);
        self.page_hold(i, None, now);
        let held = self.assistant.answered.iter_mut();
        if let Some(a) = held.rev().find(|a| a.item.id == id) {
            a.words.fill = Some(Box::new(f));
        }
    }

    /// Hold the answers `f` to `item`, and go on. `past`: the y/n that sends them past a refusal.
    pub(super) fn dialog_hold(
        &mut self,
        item: AItem,
        f: Fill,
        past: Option<&super::Confirm>,
        now: Instant,
    ) {
        let asks = self.dialog_asks(&item, &f);
        let anyway = past.and_then(|c| self.anyway_held(c, asks.as_ref()));
        let mut reply = Reply::own(item.clone(), &f.text());
        reply.asks = asks;
        let left = f.left(false);
        let words = Words {
            text: f.text(),
            reply,
            anyway,
            past: past.map(|c| self.open_question(c)),
            fill: Some(Box::new(f)),
        };
        self.assistant.fills.remove(&item.id);
        self.assistant.fills.extend(left.map(|f| (item.id, f)));
        self.page_held(item, words, past.is_some(), now);
    }

    /// `ctrl+y` while writing: what was cleared here last, else the newest words that are kept
    /// aside. Whether there are any of those.
    fn dialog_yank(&mut self) -> bool {
        let Some((_, mut f)) = self.dialog_here().filter(|(_, f)| !f.aside.is_empty()) else {
            return false;
        };
        let killed = f.slot_mut().map(|s| s.words.take_killed());
        let text = killed.filter(|t| !t.is_empty()).or_else(|| f.aside.pop());
        if let Some(s) = f.slot_mut() {
            for c in text.unwrap_or_default().chars() {
                s.words.insert(c);
            }
        }
        self.dialog_put(f);
        true
    }

    /// The answers `f`, taken back or not sent, are in their dialog again. `asleep`: they came by
    /// themselves, and wait for `tab`. What was written there meanwhile is kept, and goes with
    /// nothing by itself.
    pub(super) fn dialog_back(&mut self, mut f: Fill, asleep: bool) {
        let id = f.item.id;
        f.asleep = asleep;
        f.given = true;
        let st = &mut self.assistant;
        let mut more: Vec<String> = Vec::new();
        if let Some(now) = st.fills.remove(&id) {
            more.extend(now.words().map(str::to_owned));
        }
        let says = st.says_at(id);
        if let Some(r) = st.replies.remove(&id) {
            let typed = r.of.iter().filter_map(|g| g.typed());
            more.extend(typed.map(str::to_owned));
        }
        more.retain(|t| !f.words().any(|w| w == t));
        if says || st.field == Some(Field::Dialog(id)) {
            // Its line stays open, on the same words.
            if matches!(f.tab, Tab::Job | Tab::Submit) {
                f.tab = Tab::Question(0);
            }
            if let (Some(t), Some(s)) = (more.pop(), f.slot_mut()) {
                let was = s.typed().map(str::to_owned);
                let both: Vec<String> = was.into_iter().chain([t]).collect();
                s.words.set(&both.join("\n"));
            }
            st.field = Some(Field::Dialog(id));
        }
        f.aside.extend(more);
        self.dialog_put(f);
    }

    /// Words in the dialog of `id` while its answer is on its way, for the tests.
    #[cfg(test)]
    pub fn write_meanwhile(&mut self, id: i64, text: &str) {
        let Some(a) = self.assistant.answer_of(id) else {
            return;
        };
        let mut f = Fill::open(&a.item, &[DialogQuestion::default()], false);
        f.of[0].words.set(text);
        self.dialog_put(f);
    }

    /// The job `id` stays put off: nothing went to its session.
    pub fn assistant_kept(&mut self, id: i64, now: Instant) {
        self.assistant.answered.retain(|a| a.item.id != id);
        self.page_sync(now);
        self.set_status("still under your jobs: nothing was sent", false, now);
    }

    /// The answers to `id` are with its session, in one message.
    pub fn assistant_sent_as_one(&mut self, id: i64, now: Instant) {
        let waited = (self.assistant.answer_of(id)).is_some_and(|a| a.item.hook);
        self.assistant_sent(id, now);
        // Without a hook the dialog said it before.
        if waited && !self.assistant.writing() {
            let text = "sent as one message: its dialog took it as its first answer";
            self.set_status(text, false, now);
        }
    }

    /// Whether the server takes an answer for each question.
    pub(super) fn dialog_by_question(&self) -> bool {
        let all = &self.snap.server_capabilities;
        all.iter()
            .any(|c| c == server_capability::ASSISTANT_ANSWERS)
    }
}

/// What a pick rests on, in the assistant's voice.
pub(super) fn rests_on(q: &DialogQuestion) -> &'static str {
    if is_guess(q) {
        "My guess"
    } else {
        "I'd say"
    }
}
