//! What the owner has given so far for one decision, at its questions: the answers ticked and the
//! words typed under them. It stays with its decision until it is sent or cleared, wherever the
//! cursor goes, and an answer never goes to another question than the one it was given to.

use std::time::Instant;

use super::asks::Asks;
use super::brief::{self, Brief, Rec};
#[cfg(test)]
use super::sends::Way;
use super::sends::Words;
use super::{item_peek, AItem, App, Field, State, AGREE_AFTER, OWN_MOVE_FOR, REPEAT_GAP};
use crate::fleet::ask::{self, Missing};
use crate::fleet::proto::{BriefPart, PrInfo};
use crate::fleet::view::input::Input;

/// What is said on the title's row, and by an `enter` that is ignored for it.
pub(super) const CHANGED: &str = "what it asks changed";

/// A question, and what the owner gave for it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Given {
    /// None for what a decision that asks one thing asks.
    pub q: Option<BriefPart>,
    /// The answer ticked, as its words.
    pub pick: Option<String>,
    /// The owner's own words. They go before a tick.
    pub words: Input,
    /// It is no longer asked: its words are kept, and never sent.
    pub gone: bool,
}

impl Given {
    fn new(q: Option<BriefPart>) -> Given {
        Given {
            q,
            ..Given::default()
        }
    }

    /// The owner's own words, when there are any.
    pub fn typed(&self) -> Option<&str> {
        let t = self.words.text.trim();
        (!t.is_empty()).then_some(t)
    }

    pub fn any(&self) -> bool {
        self.typed().is_some() || self.pick.is_some()
    }

    /// The number, from 0, of the option ticked.
    pub fn ticked(&self) -> Option<usize> {
        let options = &self.q.as_ref()?.options;
        options.iter().position(|o| Some(o) == self.pick.as_ref())
    }

    /// Whether this is question `q` with the same answers, whatever is suggested.
    fn is(&self, q: Option<&BriefPart>) -> bool {
        match (&self.q, q) {
            (Some(a), Some(b)) => a.label == b.label && a.ask == b.ask && a.options == b.options,
            (None, None) => true,
            _ => false,
        }
    }
}

/// The answers to one decision that were not sent yet.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Reply {
    /// What they answer, as last listed: the words outlive it. For words to a session that asked
    /// nothing, an item of the view's own ([`App::say_item`]).
    pub item: Box<AItem>,
    /// The questions as they are asked, one at least; then those no longer asked whose words are
    /// kept ([`Given::gone`]).
    pub of: Vec<Given>,
    /// What the session is to be asked for first, ticked in the place of an answer. The owner's own
    /// words go before it, as they do before a tick.
    pub ask: Option<Vec<Missing>>,
    /// The question the keys are on: none when all of several have an answer. One that is gone
    /// only while the owner writes there.
    pub at: Option<usize>,
    /// What sending the ticked answers does, as it was when the owner last changed one: a brief
    /// that changes before `enter` doesn't drop it.
    pub asks: Option<Asks>,
    /// The cursor came here by itself ([`Reply::rests`]).
    pub asleep: bool,
    /// What is asked changed since the owner's last key.
    pub changed: bool,
    /// The key that answered last, and until when it is ignored.
    pub key: Option<(char, Instant)>,
    /// After a press that was ignored, every key that answers is until then: what was typed on
    /// was meant for the question the lost one would have led to.
    pub shut: Option<Instant>,
}

impl Reply {
    /// None yet to the questions `parts`, or to the one thing `item` asks.
    pub fn new(item: AItem, parts: &[BriefPart]) -> Reply {
        let mut of: Vec<Given> = parts.iter().cloned().map(|p| Given::new(Some(p))).collect();
        if of.is_empty() {
            of.push(Given::default());
        }
        Reply {
            item: Box::new(item),
            of,
            ask: None,
            at: Some(0),
            asks: None,
            asleep: false,
            changed: false,
            key: None,
            shut: None,
        }
    }

    /// Whether what was given here earlier waits for a key of the owner's: the cursor came here by
    /// itself, so an `enter` may be meant for what was there. They show as answers that came back
    /// do, and `tab`, a number, `space` or an arrow away and back takes them up.
    pub fn rests(&self) -> bool {
        self.asleep && self.answers() > 0
    }

    /// `text` as the owner's own words.
    pub fn own(item: AItem, text: &str) -> Reply {
        let mut r = Reply::new(item, &[]);
        r.of[0].words.set(text);
        r
    }

    /// What the session is asked for, when that is what goes.
    pub fn asking(&self) -> Option<&[Missing]> {
        self.ask.as_deref().filter(|_| !self.has_typed())
    }

    /// Tick `option` at question `n`. An ask that was ticked is not any more.
    pub fn pick(&mut self, n: usize, option: String) {
        self.of[n].pick = Some(option);
        self.ask = None;
    }

    /// Keep `words` beside what is given here: they go with nothing.
    pub fn keep(&mut self, words: &str) {
        let mut g = Given {
            gone: true,
            ..Given::default()
        };
        g.words.set(words);
        self.of.push(g);
    }

    /// The questions that are asked.
    pub fn asked(&self) -> &[Given] {
        let n = self.of.iter().take_while(|g| !g.gone).count();
        &self.of[..n]
    }

    /// The words kept of questions that are no longer asked.
    pub fn kept(&self) -> &[Given] {
        &self.of[self.asked().len()..]
    }

    /// Whether they are several, each with a label.
    pub fn several(&self) -> bool {
        self.of[0].q.is_some() && !self.of[0].gone
    }

    /// The marked question, when it is still asked.
    pub fn marked(&self) -> Option<&Given> {
        self.asked().get(self.at?)
    }

    /// Whether the owner writes where nothing is asked any more.
    pub fn at_gone(&self) -> bool {
        self.at.is_some_and(|n| n >= self.asked().len())
    }

    /// The owner's own words at question `n`, when there are any.
    pub fn typed(&self, n: usize) -> Option<&str> {
        self.asked().get(n)?.typed()
    }

    /// Whether question `n` has an answer.
    pub fn given(&self, n: usize) -> bool {
        self.asked().get(n).is_some_and(Given::any)
    }

    /// The questions, from 0, without an answer.
    pub fn left(&self) -> Vec<usize> {
        let asked = self.asked().iter().enumerate();
        asked.filter(|(_, g)| !g.any()).map(|(n, _)| n).collect()
    }

    /// How many questions have an answer; one for an ask.
    pub fn answers(&self) -> usize {
        if self.asking().is_some() {
            return 1;
        }
        self.asked().len() - self.left().len()
    }

    /// Whether every question has an answer, or the session is asked first.
    pub fn full(&self) -> bool {
        self.asking().is_some() || self.left().is_empty()
    }

    /// Whether some of it is the owner's own words, kept ones too; and whether some answer is.
    pub fn has_words(&self) -> bool {
        self.of.iter().any(|g| g.typed().is_some())
    }

    /// How many questions have the owner's own words, kept ones too.
    pub fn words(&self) -> usize {
        self.of.iter().filter(|g| g.typed().is_some()).count()
    }

    pub fn has_typed(&self) -> bool {
        self.asked().iter().any(|g| g.typed().is_some())
    }

    /// Whether something is ticked.
    pub fn has_picks(&self) -> bool {
        self.ask.is_some() || self.of.iter().any(|g| g.pick.is_some())
    }

    pub fn is_empty(&self) -> bool {
        !self.has_words() && !self.has_picks()
    }

    /// Mark the next question without an answer after the marked one, round to the first; none
    /// when all of several have one.
    pub fn go_on(&mut self) {
        let left = self.left();
        let after = left.iter().find(|n| Some(**n) > self.at);
        let next = after.or(left.first()).copied();
        self.at = next.or((!self.several()).then_some(0));
    }

    fn restart(&mut self) {
        self.at = None;
        self.go_on();
        self.key = None;
        self.shut = None;
    }

    /// Each question's answer as it is sent, under its label where there are several.
    pub fn lines(&self) -> Vec<Option<String>> {
        let asked = self.asked();
        if !self.several() {
            let one = asked[0].typed().or(asked[0].pick.as_deref().map(str::trim));
            return vec![one.map(str::to_owned)];
        }
        let parts: Vec<BriefPart> = asked.iter().filter_map(|g| g.q.clone()).collect();
        let picks: Vec<Option<usize>> = asked.iter().map(Given::ticked).collect();
        let words: Vec<Option<&str>> = asked.iter().map(Given::typed).collect();
        brief::said(&parts, &picks, &words)
    }

    /// The reply, as it is sent.
    pub fn text(&self) -> String {
        let lines: Vec<String> = self.lines().into_iter().flatten().collect();
        lines.join("\n")
    }

    /// Untick everything; the owner's own words stay.
    pub fn untick(&mut self) {
        self.drop_picks();
        self.restart();
    }

    /// The same, with the marked question where it is: words may be typed there.
    pub fn drop_picks(&mut self) {
        for g in &mut self.of {
            g.pick = None;
        }
        self.ask = None;
        self.asks = None;
        if self.at.is_none() {
            self.go_on();
        }
    }

    /// What of it is sent, and what is not: the words of questions that are gone.
    /// An ask under words of the owner's is not sent, so it is done with.
    pub fn split(mut self) -> (Reply, Option<Reply>) {
        if self.asking().is_none() {
            self.ask = None;
        }
        let kept = self.of.split_off(self.asked().len());
        let rest = (!kept.is_empty()).then(|| {
            let mut r = Reply::new((*self.item).clone(), &[]);
            r.of.extend(kept);
            r
        });
        self.restart();
        self.changed = false;
        (self, rest)
    }

    /// Follow the questions as they are asked now, `parts` (none for one thing): an answer stays
    /// with its question where that is still asked with the same answers, else a tick goes and the
    /// owner's words are kept apart. `writing`: the marked one is being written at, and stays
    /// marked whatever became of it. Whether other things are asked now.
    pub fn fit(&mut self, parts: &[BriefPart], writing: bool) -> bool {
        let now: Vec<Option<&BriefPart>> = match parts {
            [] => vec![None],
            _ => parts.iter().map(Some).collect(),
        };
        let was = self.asked();
        let same = was.len() == now.len() && was.iter().zip(&now).all(|(g, q)| g.is(*q));
        let mut old: Vec<(Option<usize>, Given)> = (std::mem::take(&mut self.of).into_iter())
            .enumerate()
            .map(|(n, g)| (Some(n), g))
            .collect();
        let marked = self.at.take();
        for q in now {
            let found = old.iter().position(|(_, g)| g.is(q));
            let (n, mut g) = found.map_or_else(|| (None, Given::default()), |at| old.remove(at));
            if n.is_some() && n == marked {
                self.at = Some(self.of.len());
            }
            g.q = q.cloned();
            g.gone = false;
            self.of.push(g);
        }
        for (n, mut g) in old {
            let here = writing && n == marked;
            if g.pick.take().is_some() {
                // A tick that went: what it did is no part of the reply any more.
                self.asks = None;
            }
            if here {
                self.at = Some(self.of.len());
            }
            if here || g.typed().is_some() {
                g.gone = true;
                self.of.push(g);
            }
        }
        if !same {
            self.ask = None;
            self.key = None;
            self.shut = None;
            if self.at.is_none() {
                self.go_on();
            }
        }
        !same
    }

    /// What it holds, short.
    pub fn count(&self) -> String {
        if let Some(m) = self.asking() {
            return format!("ask for {}", ask::short(m));
        }
        match self.answers() {
            _ if !self.has_picks() => "your words".into(),
            1 => "1 answer".into(),
            n => format!("{n} answers"),
        }
    }
}

/// What of a decision's answers its block shows.
pub(super) struct Shown {
    pub reply: Reply,
    /// They came back, or were given earlier, and the cursor landed here by itself: `tab` takes
    /// them up.
    pub waiting: bool,
    /// Words are being typed at the marked question.
    pub writing: bool,
    /// The note of a "that was wrong" is being typed: no number or `tab` answers.
    pub noting: bool,
    /// "Send anyway?" is under them.
    pub asked: bool,
    /// What sending them does is under them.
    pub tells: bool,
}

impl State {
    /// The decision or session the cursor is on, as its answers are kept.
    pub(super) fn here(&self) -> Option<i64> {
        if let Some(c) = &self.card {
            return Some(c.id);
        }
        let s = self.page.as_ref()?.session_here()?;
        self.says.get(s).copied()
    }

    /// The answers given where the cursor is, that the keys act on.
    pub(super) fn reply(&self) -> Option<&Reply> {
        let r = self.replies.get(&self.here()?)?;
        (!r.is_empty() && !r.rests()).then_some(r)
    }

    /// The same, when there is something to send.
    pub(super) fn answers(&self) -> Option<&Reply> {
        self.reply().filter(|r| r.answers() > 0)
    }

    /// What `enter` would send of them.
    pub fn reply_text(&self) -> String {
        self.reply().map(Reply::text).unwrap_or_default()
    }

    /// What waits unsent for `id`, short: what is given now, else what came back.
    pub(super) fn unsent_count(&self, id: i64) -> Option<String> {
        if let Some(f) = self.fills.get(&id).filter(|f| f.kept()) {
            let n = f.of.iter().filter(|s| s.answered()).count();
            return Some(match (f.several(), f.has_words()) {
                (true, _) if n > 1 => format!("{n} answers"),
                (_, true) => "your words".into(),
                _ => "1 answer".into(),
            });
        }
        let kept = self.replies.get(&id).filter(|r| !r.is_empty());
        (kept.filter(|r| r.answers() > 0))
            .or(self.returned.get(&id).map(|r| &r.words.reply))
            .or(kept)
            .map(Reply::count)
    }

    /// The same as its row says it, in `max` characters where it has a shorter way to.
    pub(super) fn unsent(&self, id: i64, max: usize) -> Option<String> {
        let c = self.unsent_count(id)?;
        let asks = self.replies.get(&id).is_some_and(|r| r.asking().is_some());
        if asks {
            // Nothing failed: it is only ticked.
            let whole = format!("{c}: enter not pressed yet");
            let fits = whole.chars().count() <= max;
            return Some(if fits {
                whole
            } else {
                format!("{c}: no enter yet")
            });
        }
        Some(match self.returned.get(&id) {
            // It may have arrived: that is what is said.
            Some(r) if r.unconfirmed => r.said(),
            // One that never went is told from one that came back.
            Some(_) => format!("{c} came back"),
            None => format!("{c}, not sent"),
        })
    }

    /// Whether the owner's own words are kept for `id`.
    pub(super) fn has_words(&self, id: i64) -> bool {
        self.replies.get(&id).is_some_and(Reply::has_words)
            || self.fills.get(&id).is_some_and(|f| f.has_words())
            // A line that is open is kept, too.
            || self.says_at(id)
    }

    /// How many words of the owner's stay with `id` beside an answer that goes.
    pub(super) fn words_left(&self, id: i64) -> usize {
        let fill = self.fills.get(&id).map_or(0, |f| f.words().count());
        self.replies.get(&id).map_or(0, Reply::words) + fill
    }

    /// Whether the owner writes at `id`.
    pub(super) fn says_at(&self, id: i64) -> bool {
        self.field == Some(Field::Say(id))
    }

    /// The answers for `id` that came back or that rest ([`Reply::rests`]), while they are not
    /// taken up.
    pub(super) fn waiting(&self, id: i64) -> Option<&Reply> {
        if let Some(r) = self.replies.get(&id).filter(|r| r.rests()) {
            return Some(r);
        }
        let r = self.returned.get(&id)?;
        (!self.is_up(id) && !self.says_at(id)).then_some(&r.words.reply)
    }

    /// Whether what came back for `id` is taken up again: answers are given there, or its words are
    /// among those kept, also of a question that is gone.
    pub(super) fn is_up(&self, id: i64) -> bool {
        let r = self.replies.get(&id);
        // Words that were there beside it are others.
        let taken = self.returned.get(&id).is_none_or(|r| r.taken_up);
        taken && r.is_some_and(|r| r.answers() > 0 || r.has_words())
    }

    /// The decision `id` is off the list with nothing given: words that came back or rest stay,
    /// unsent.
    pub(super) fn forget(&mut self, id: i64) {
        if let Some(r) = self.replies.get_mut(&id) {
            r.drop_picks();
        }
        self.replies.retain(|k, r| *k != id || r.has_words());
        // As it was taken up, or else it is back beside what is kept there.
        let up = self.is_up(id);
        let back = self.returned.remove(&id).map(|r| r.words.reply);
        if let Some(r) = back.filter(|r| !up && r.has_typed()) {
            self.put_back(id, r);
        }
    }

    /// Answers that were on their way are at their questions again, before the words kept there.
    pub(super) fn put_back(&mut self, id: i64, mut r: Reply) {
        let rest = self.replies.remove(&id);
        r.of.extend(rest.into_iter().flat_map(|r| r.of).filter_map(|g| {
            let kept = Given {
                gone: true,
                pick: None,
                ..g
            };
            kept.typed().is_some().then_some(kept)
        }));
        self.replies.insert(id, r);
    }

    /// Put `words` before what is being written.
    pub(super) fn write_before(&mut self, mut words: Vec<String>) {
        if let Some(Field::Dialog(_)) = self.field {
            let to = self.typing_mut();
            words.extend((!to.text.trim().is_empty()).then(|| to.text.clone()));
            to.set(&words.join("\n"));
            return;
        }
        let Some(Field::Say(id)) = self.field else {
            return;
        };
        let Some(r) = self.replies.get_mut(&id) else {
            return;
        };
        let n = r.at.filter(|_| !r.at_gone()).unwrap_or(r.asked().len() - 1);
        r.at = Some(n);
        let g = &mut r.of[n];
        words.extend(g.typed().map(str::to_owned));
        g.words.set(&words.join("\n"));
    }

    /// Nothing is typed any more. The words stay where they are.
    pub(super) fn stop_writing(&mut self) {
        let id = match self.field.take() {
            Some(Field::Say(id)) => id,
            _ => return,
        };
        if let Some(r) = self.replies.get_mut(&id) {
            r.of.retain(|g| !g.gone || g.typed().is_some());
            if r.at_gone() {
                r.restart();
            }
        }
    }

    /// The next `enter` does nothing for a moment, and says `why`.
    pub(super) fn pause(&mut self, now: Instant, why: &'static str) {
        self.enter_after = Some((now + OWN_MOVE_FOR, why));
    }

    /// The words being typed at a question or to a session, and that session's id.
    pub fn saying(&self) -> Option<(&Input, &str)> {
        let id = match self.field {
            Some(Field::Say(id)) => id,
            Some(Field::Dialog(id)) => {
                let f = self.fills.get(&id)?;
                return Some((&f.slot()?.words, f.item.session_id.as_str()));
            }
            _ => return None,
        };
        let r = self.replies.get(&id)?;
        Some((&r.of.get(r.at?)?.words, r.item.session_id.as_str()))
    }

    /// The text that is being typed. (With nothing being typed, one that goes nowhere.)
    pub fn typing_mut(&mut self) -> &mut Input {
        let words = match self.field {
            Some(Field::Say(id)) => (self.replies.get_mut(&id))
                .and_then(|r| r.of.get_mut(r.at?))
                .map(|g| &mut g.words),
            Some(Field::Dialog(id)) => {
                // Asked twice: the borrow of the first would last.
                match self.fills.get(&id).is_some_and(|f| f.slot().is_some()) {
                    true => self
                        .fills
                        .get_mut(&id)
                        .and_then(|f| f.slot_mut())
                        .map(|s| &mut s.words),
                    false => None,
                }
            }
            Some(Field::Note) => self.compose.as_mut().map(|c| &mut c.text),
            Some(Field::Start) => (self.page.as_ref())
                .and_then(|p| (self.starts).get_mut(&(p.profile.clone(), p.project.clone()))),
            None => None,
        };
        words.unwrap_or(&mut self.spare)
    }
}

impl App {
    /// The questions the open decision asks, when it asks several and can be answered.
    fn reply_parts(&self) -> Vec<BriefPart> {
        let st = &self.assistant;
        let Some(id) = st.card.as_ref().map(|c| c.id) else {
            return Vec::new();
        };
        if st.answer_of(id).is_some()
            || st.noted(id)
            || st.returned.get(&id).is_some_and(|r| r.more)
        {
            return Vec::new();
        }
        match self.card_brief() {
            Some((_, b)) if matches!(b.rec, Rec::Parts) => b.parts,
            _ => Vec::new(),
        }
    }

    /// Keep the open decision's answers with its questions as they are asked now. When they are
    /// others, or its session stopped anew, its title says so and `enter` waits.
    pub(in crate::fleet::view) fn reply_fit(&mut self, now: Instant) {
        self.dialog_first_seen();
        self.dialogs_close();
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return;
        };
        // While its answer is back and not taken up, what is kept stays apart from it.
        let st = &self.assistant;
        if st.waiting(id).is_some() || !st.replies.contains_key(&id) {
            return;
        }
        // One that is no longer listed asks nothing any more: its words stay as they are.
        let Some(i) = self.assistant.card_item() else {
            return;
        };
        let parts = self.reply_parts();
        let st = &mut self.assistant;
        let writing = st.says_at(id);
        let Some(r) = st.replies.get_mut(&id) else {
            return;
        };
        let moved = r.item.fingerprint != i.fingerprint;
        let any = writing || !r.is_empty();
        // The one question it asks, or its answers, are others: a tick was not for that. Where it
        // has none the owner read how the judge puts it; beside one, that may be reworded.
        let read = |i: &AItem| {
            let q = i
                .question
                .as_deref()
                .map(str::trim)
                .filter(|q| !q.is_empty());
            let b = i.brief.as_deref().filter(|_| q.is_none());
            let said = b.map(|b| (b.topic.clone(), b.needs.clone()));
            (q.map(str::to_owned), said)
        };
        let others = |a: &AItem, b: &AItem| {
            let (was, are) = (&a.suggested_answers, &b.suggested_answers);
            read(a) != read(b) || (!was.is_empty() && !are.is_empty() && was != are)
        };
        let other = !r.several() && r.has_picks() && r.ask.is_none() && others(&r.item, &i);
        if other {
            r.drop_picks();
        }
        *r.item = i;
        if !(r.fit(&parts, writing) || moved || other) || !any {
            return;
        }
        r.changed = true;
        st.enter_after = Some((now + AGREE_AFTER, "what it asks changed: look again"));
        let asked = st.confirm.take_if(|c| c.id == id).is_some();
        let kept = r.asks.take();
        self.note_asks();
        if let Some(r) = self.assistant.replies.get_mut(&id) {
            r.asks = r.asks.take().or(kept);
        }
        if asked {
            self.set_status("what it asks changed: look again", false, now);
        }
    }

    /// The answers for `id` that came back or rest are taken up, at its questions as they are asked
    /// now. Whether there were any.
    pub(super) fn take_up(&mut self, id: i64, now: Instant) -> bool {
        // Also with nothing given yet: what the owner writes from here on is live.
        let kept = self.assistant.replies.get_mut(&id);
        let rests = kept.is_some_and(|r| {
            let rests = r.rests();
            r.asleep = false;
            rests
        });
        if rests {
            self.asks_fit();
            self.reply_fit(now);
            return true;
        }
        // A dialog has them already.
        if self.assistant.fills.contains_key(&id) {
            return false;
        }
        let Some(mut r) = self.assistant.waiting(id).cloned() else {
            return false;
        };
        if let Some(i) = self.page_item(id) {
            // That its session moved on is what sent them back.
            *r.item = i;
        }
        self.assistant.put_back(id, r);
        if let Some(r) = self.assistant.returned.get_mut(&id) {
            r.taken_up = true;
        }
        self.asks_fit();
        self.reply_fit(now);
        true
    }

    /// The answers of the open decision to change: none yet are begun.
    pub(super) fn reply_mut(&mut self) -> Option<&mut Reply> {
        let id = self.assistant.here()?;
        self.take_up(id, Instant::now());
        if !self.assistant.replies.contains_key(&id) {
            let r = Reply::new(self.page_item(id)?, &self.reply_parts());
            self.assistant.replies.insert(id, r);
        }
        self.assistant.replies.get_mut(&id)
    }

    /// Note what sending the answers here does, now that the owner changed one.
    pub(super) fn note_asks(&mut self) {
        let Some((id, (_, b))) = self.assistant.here().zip(self.card_brief()) else {
            return;
        };
        let asks = (self.assistant.reply()).and_then(|r| self.reply_asks(r, &b));
        if let Some(r) = self.assistant.replies.get_mut(&id) {
            r.asks = asks;
        }
    }

    /// The pull requests of the session of `i`, and whether each is open.
    pub(super) fn prs_of(&self, i: &AItem) -> Vec<(u64, bool)> {
        let s = self.assistant_session_of(i);
        let prs = s.map_or(&[][..], |s| &s.info.prs[..]);
        let open =
            |p: &PrInfo| !matches!(p.state.to_ascii_lowercase().as_str(), "merged" | "closed");
        prs.iter().map(|p| (p.number, open(p))).collect()
    }

    /// What sending the answers `r` does: only of what is ticked, never of the owner's own words.
    fn reply_asks(&self, r: &Reply, b: &Brief) -> Option<Asks> {
        let card = self.assistant.card.as_ref()?;
        let i = self.assistant.card_item()?;
        let peek = item_peek(&i, card.peek.as_ref());
        let prs = self.prs_of(&i);
        if r.several() {
            let ticked = |g: &Given| g.ticked().filter(|_| g.typed().is_none());
            let picks: Vec<Option<usize>> = r.asked().iter().map(ticked).collect();
            return brief::asks_built(&i, peek, b, &picks, r.has_typed(), &prs);
        }
        let g = r.asked().first().filter(|g| g.typed().is_none())?;
        brief::asks_one(&i, peek, g.pick.as_deref()?, &prs)
    }

    /// What `enter` does besides sending: as it was when the answers were given, or as it is.
    pub(super) fn send_asks(&self) -> Option<Asks> {
        let r = self.assistant.reply()?;
        let (_, b) = self.card_brief()?;
        r.asks.clone().or_else(|| self.reply_asks(r, &b))
    }

    /// The answers of decision `i` as its block shows them.
    pub(super) fn shown_of(&self, i: &AItem, b: &Brief) -> Shown {
        let st = &self.assistant;
        let waiting = st.waiting(i.id);
        let kept = st.replies.get(&i.id);
        let mut reply = (waiting.or(kept).cloned()).unwrap_or_else(|| Reply::new(i.clone(), &[]));
        // What came back has its kept words apart.
        if waiting.is_some() && !reply.rests() {
            reply
                .of
                .extend(kept.into_iter().flat_map(|r| r.kept().iter().cloned()));
        }
        let parts = match b.rec {
            Rec::Parts if !st.noted(i.id) && !st.returned.get(&i.id).is_some_and(|r| r.more) => {
                &b.parts[..]
            }
            _ => &[],
        };
        let writing = st.here() == Some(i.id) && st.says_at(i.id);
        reply.fit(parts, writing);
        Shown {
            waiting: waiting.is_some(),
            writing,
            noting: st.compose.as_ref().is_some_and(|c| c.id == i.id),
            asked: st.confirm.as_ref().is_some_and(|c| c.id == i.id),
            tells: st.here() == Some(i.id) && self.enter_sends() && self.send_asks().is_some(),
            reply,
        }
    }

    /// `space`: write at the question the keys are on, or to the session under the cursor.
    pub(super) fn say_open(&mut self) {
        self.help = false;
        // A question's words are written in its dialog, and nowhere out of sight.
        if self.dialog_paste() {
            return;
        }
        if self.assistant.card.is_none() {
            self.say_item();
        }
        let Some(id) = self.assistant.here() else {
            return;
        };
        let Some(r) = self.reply_mut() else {
            return;
        };
        r.at = r.at.or(Some(r.asked().len() - 1));
        self.assistant.field = Some(Field::Say(id));
        self.fresh_completions();
        // A hint about what was there before is done with (a paste is no key).
        self.drop_notice();
        self.part_in_sight();
    }

    /// How many characters a row of what is being typed holds.
    pub(in crate::fleet::view) fn typing_room(&self) -> usize {
        if self.assistant.on_line() {
            return crate::fleet::view::ui::input_room(self.width);
        }
        let width = self.width as usize;
        if let Some((_, slot)) = self.assistant.dialog_writes() {
            let edge = match self.assistant.card_open() {
                true => width.min(super::CARD_WIDTH),
                false => super::page::page_width(width),
            };
            return super::dialog::draw::typing_room(slot, self.assistant.card_open(), edge);
        }
        let place = if self.assistant.card_open() {
            super::parts::Place::on_card(width)
        } else {
            super::parts::Place::on_page(super::page::page_width(width))
        };
        place.typing_room()
    }

    /// After an edit of the owner's own words.
    pub(in crate::fleet::view) fn say_edited(&mut self) {
        if matches!(self.assistant.field, Some(Field::Say(_))) {
            self.note_asks();
            self.part_in_sight();
        }
    }

    /// `ctrl+y` while writing: what was cleared here last, else the newest words kept of a
    /// question that is gone, which are then this one's. Whether there were such.
    pub(super) fn say_yank(&mut self) -> bool {
        let Some(Field::Say(id)) = self.assistant.field else {
            return false;
        };
        let Some(r) = self.assistant.replies.get_mut(&id) else {
            return false;
        };
        let Some(at) = r.at.filter(|_| !r.at_gone() && !r.kept().is_empty()) else {
            return false;
        };
        let mut text = r.of[at].words.take_killed();
        if text.is_empty() {
            text = r.of.pop().map(|g| g.words.text).unwrap_or_default();
        }
        for c in text.chars() {
            r.of[at].words.insert(c);
        }
        true
    }

    /// The item of the view's own that stands for the session under the cursor.
    fn say_item(&mut self) {
        let st = &self.assistant;
        let Some(p) = &st.page else {
            return;
        };
        let Some(sid) = p.session_here().map(str::to_owned) else {
            return;
        };
        let kept = st.says.get(&sid).copied();
        if kept.is_some_and(|id| st.replies.contains_key(&id) || st.returned.contains_key(&id)) {
            return;
        }
        let name = (self.snap.sessions.iter())
            .find(|s| s.info.session_id == sid)
            .map(|s| s.info.name.clone());
        let Some(name) = name else {
            return;
        };
        let id = kept.unwrap_or(-(st.says.len() as i64) - 1);
        let item = AItem::of_session(id, &p.profile, &p.project, &sid, &name);
        let st = &mut self.assistant;
        st.says.insert(sid, id);
        st.replies.insert(id, Reply::new(item, &[]));
    }

    /// `esc` with nothing being typed: untick what is ticked, and never a word of the owner's.
    /// Whether that was what the key did.
    pub(super) fn reply_esc(&mut self, now: Instant) -> bool {
        let again = std::mem::take(&mut self.assistant.leaving);
        let Some(id) = self.assistant.here() else {
            return false;
        };
        let r = self.assistant.replies.get_mut(&id);
        let Some(r) = r.filter(|r| !r.rests()) else {
            return false;
        };
        if r.has_picks() {
            r.untick();
            self.reply_less(id);
            return true;
        }
        if r.has_words() && !again {
            self.assistant.leaving = true;
            let text = "your words here are not sent: enter sends them, ctrl+c clears them";
            self.set_status(text, false, now);
            return true;
        }
        false
    }

    /// An answer for `id` was cleared: with none left (an ask is none), those that came back are
    /// given up too.
    fn reply_less(&mut self, id: i64) {
        self.note_asks();
        if self
            .assistant
            .replies
            .get(&id)
            .is_some_and(|r| r.answers() == 0 || r.asking().is_some())
        {
            self.assistant.returned.remove(&id);
        }
    }

    /// `ctrl+c`: clear one question, its words before its tick: the marked one, else the last
    /// before it that has something, else any other. Whether there was one. `ctrl+y` puts the
    /// words back.
    pub(super) fn reply_clear(&mut self) -> bool {
        let Some(id) = self.assistant.here() else {
            return false;
        };
        let st = &mut self.assistant;
        let writing = st.says_at(id);
        let Some(r) = st.replies.get_mut(&id).filter(|r| !r.rests()) else {
            return false;
        };
        if !writing && r.asking().is_some() {
            r.untick();
            self.reply_less(id);
            return true;
        }
        let upto = r.at.map_or(r.asked().len(), |n| n + 1);
        let at = (r.at.filter(|_| writing))
            .or_else(|| r.of[..upto].iter().rposition(Given::any))
            .or_else(|| r.of.iter().rposition(Given::any));
        let Some(at) = at else {
            return false;
        };
        r.at = Some(at);
        let g = &mut r.of[at];
        if writing || g.typed().is_some() {
            g.words.clear();
        } else {
            g.pick = None;
        }
        let kept = g.gone;
        // A kept one is gone with its words; what is written at closes.
        st.field = Some(Field::Say(id));
        st.stop_writing();
        // Kept words are no part of an answer that came back: that still waits.
        if !kept {
            self.reply_less(id);
        }
        true
    }

    /// Whether this `enter` is the second press of one that did something: dropped, and said.
    pub(super) fn enter_too_soon(&mut self, now: Instant) -> bool {
        let Some((until, why)) = self.assistant.enter_after.filter(|(t, _)| now < *t) else {
            self.assistant.enter_after = None;
            return false;
        };
        self.assistant.enter_after = Some((until.max(now + REPEAT_GAP), why));
        self.set_status(why, false, now);
        true
    }

    /// The answers for `id`, off their decision and on their way. The words of questions that are
    /// gone stay there.
    pub(super) fn reply_words(&mut self, id: i64) -> Option<Words> {
        let (reply, rest) = self.assistant.replies.remove(&id)?.split();
        if let Some(rest) = rest {
            self.assistant.replies.insert(id, rest);
        }
        let text = reply.text();
        Some(Words {
            text,
            reply,
            anyway: None,
            past: None,
            fill: None,
        })
    }

    /// Whether the session under the cursor can be written to.
    pub(super) fn session_can_say(&self) -> bool {
        let st = &self.assistant;
        let on = |p: &super::page::Page| p.session_here().is_some();
        if st.card.is_some() || !st.page.as_ref().is_some_and(on) {
            return false;
        }
        let out = st.here().and_then(|id| st.answer_of(id));
        out.is_none_or(|a| a.way.there())
    }
}

#[cfg(test)]
impl State {
    /// The item and the label of the question that is written at.
    pub fn asked_here(&self) -> (i64, String) {
        let id = self.here().unwrap_or(0);
        let q = self.replies.get(&id).and_then(|r| r.marked()?.q.clone());
        (id, q.map(|q| q.label).unwrap_or_default())
    }

    /// The newest answer that is held.
    pub fn held_text(&self) -> Option<(i64, String)> {
        let held = |a: &&super::Answered| matches!(a.way, Way::Held { .. });
        let a = self.answered.iter().rev().find(held)?;
        Some((a.item.id, a.words.text.clone()))
    }

    /// Every answer that is held, oldest first.
    pub fn held_all(&self) -> Vec<(i64, String)> {
        let held = self.answered.iter();
        let held = held.filter(|a| matches!(a.way, Way::Held { .. }));
        held.map(|a| (a.item.id, a.words.text.clone())).collect()
    }

    /// The notes: what each is told by, its session, its machine, its words and whether it is lost.
    pub fn notes_all(&self) -> Vec<(u64, String, String, String, bool)> {
        let all = self.notes.iter().map(|n| {
            let on = n.machine.clone().unwrap_or_default();
            (n.id, n.item.session_id.clone(), on, n.text.clone(), n.lost)
        });
        all.collect()
    }

    /// Each session's last machine.
    pub fn last_on_all(&self) -> std::collections::HashMap<String, String> {
        self.last_on.clone()
    }

    /// [`State::forget`]. (`x` refuses while there are words, so no key gets here with them.)
    pub fn let_go(&mut self, id: i64) {
        self.forget(id);
    }

    /// `text` for item `id` was queued on a machine, and its session has moved since.
    pub fn lose_note(&mut self, id: i64, text: &str) {
        let item = self.listed(id).expect("a listed item").clone();
        self.notes.push(super::sends::Note {
            id: 0,
            item: Box::new(item),
            text: text.to_owned(),
            machine: Some("laptop".into()),
            at: 0,
            idle: true,
            lost: true,
            hidden: false,
        });
    }

    /// The session that item `id` of the view's own stands for.
    pub fn session_of_say(&self, id: i64) -> &str {
        let mut all = self.says.iter();
        all.find(|(_, say)| **say == id).map_or("", |(sid, _)| sid)
    }

    /// Everything of the owner's that is somewhere: given, held, on its way or back from it.
    pub fn every_word(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        for r in self.replies.values() {
            out.extend(r.of.iter().map(|g| g.words.text.clone()));
        }
        out.extend(self.answered.iter().map(|a| a.words.text.clone()));
        out.extend(self.returned.values().map(|r| r.words.text.clone()));
        out.extend(self.notes.iter().map(|n| n.text.clone()));
        out.join("\n")
    }
}
