//! What the owner has given so far for one decision, at its questions: the answers ticked and the
//! words typed under them. It stays with its decision until it is sent or cleared, wherever the
//! cursor goes, and an answer never goes to another question than the one it was given to.

use std::time::Instant;

use super::asks::Asks;
use super::brief::{self, Brief, Rec};
use super::sends::{Way, Words};
use super::{answer_key, item_peek, AItem, App, Field, Sel, State, OWN_MOVE_FOR, REPEAT_GAP};
use crate::fleet::proto::BriefPart;
use crate::fleet::view::input::Input;

/// The answers to one decision that were not sent yet.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Reply {
    /// What they answer, as last listed: the words outlive it. For words to a session that asked
    /// nothing, an item of the view's own ([`App::say_item`]).
    pub item: Box<AItem>,
    /// The questions as they are asked; none where the decision asks one thing.
    pub of: Vec<BriefPart>,
    /// The option ticked at each of them.
    pub picked: Vec<Option<usize>>,
    /// The answer ticked where one thing is asked.
    pub one: Option<String>,
    /// The owner's own words at each question (one where one thing is asked).
    pub words: Vec<Input>,
    /// The question the keys are on; past the last one when none is.
    pub at: usize,
    /// What sending the ticked answers does, as it was when the last was ticked: a brief that
    /// changes before `enter` doesn't drop the question.
    pub asks: Option<Asks>,
    /// The options that was for: with others ticked it says nothing.
    asks_for: Vec<Option<usize>>,
    /// Words to questions that are no longer asked, with those questions.
    pub gone: Vec<(Option<BriefPart>, String)>,
    /// The key that answered last, and until when it is ignored.
    pub key: Option<(char, Instant)>,
    /// After a press that was ignored, every key that answers is until then: what was typed on
    /// was meant for the question the lost one would have led to.
    pub shut: Option<Instant>,
}

/// Whether `a` and `b` are the same question with the same answers, whatever is suggested.
fn same(a: &Option<BriefPart>, b: &Option<BriefPart>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.label == b.label && a.ask == b.ask && a.options == b.options,
        (None, None) => true,
        _ => false,
    }
}

impl Reply {
    pub fn new(item: AItem, of: Vec<BriefPart>) -> Reply {
        Reply {
            item: Box::new(item),
            picked: vec![None; of.len()],
            words: vec![Input::default(); of.len().max(1)],
            of,
            one: None,
            at: 0,
            asks: None,
            asks_for: Vec::new(),
            gone: Vec::new(),
            key: None,
            shut: None,
        }
    }

    /// `text` as the owner's own words.
    pub fn own(item: AItem, text: &str) -> Reply {
        let mut r = Reply::new(item, Vec::new());
        r.words[0].set(text);
        r
    }

    /// The owner's own words at question `n`, when there are any.
    pub fn typed(&self, n: usize) -> Option<&str> {
        let t = self.words.get(n)?.text.trim();
        (!t.is_empty()).then_some(t)
    }

    /// Whether question `n` has an answer.
    pub fn given(&self, n: usize) -> bool {
        self.typed(n).is_some()
            || match self.of.is_empty() {
                true => self.one.is_some(),
                false => self.picked.get(n).copied().flatten().is_some(),
            }
    }

    /// How many questions have an answer, and how many none.
    pub fn answers(&self) -> usize {
        (0..self.words.len()).filter(|n| self.given(*n)).count()
    }

    pub fn left(&self) -> usize {
        self.words.len() - self.answers()
    }

    /// Whether every question has an answer.
    pub fn full(&self) -> bool {
        self.left() == 0
    }

    /// Whether every one of several questions has an answer, and none is marked.
    pub fn settled(&self) -> bool {
        !self.of.is_empty() && self.full() && self.at >= self.of.len()
    }

    /// Whether some of it is the owner's own words, and whether some question has such an answer.
    pub fn has_words(&self) -> bool {
        !self.gone.is_empty() || self.has_typed()
    }

    pub fn has_typed(&self) -> bool {
        (0..self.words.len()).any(|n| self.typed(n).is_some())
    }

    /// Note what sending what is ticked now does.
    pub fn asks_now(&mut self, asks: Option<Asks>) {
        self.asks_for = self.screened();
        self.asks = asks;
    }

    pub fn has_picks(&self) -> bool {
        self.one.is_some() || self.picked.iter().any(Option::is_some)
    }

    pub fn is_empty(&self) -> bool {
        !self.has_words() && !self.has_picks()
    }

    /// The next question without an answer after the marked one, round to the first; past the
    /// last when all have one.
    pub fn next(&self) -> usize {
        let open = |n: &usize| !self.given(*n);
        let after = (self.at + 1..self.words.len()).find(open);
        let first = || (0..self.words.len()).find(open);
        after.or_else(first).unwrap_or(self.of.len())
    }

    /// The options that are screened: the ticked ones, and the owner's own words where they are
    /// one of the answers to the letter.
    pub fn screened(&self) -> Vec<Option<usize>> {
        (self.of.iter().enumerate())
            .map(|(n, p)| match self.typed(n) {
                Some(t) => p
                    .options
                    .iter()
                    .position(|o| answer_key(o) == answer_key(t)),
                None => self.picked[n],
            })
            .collect()
    }

    /// Each of several questions' answer as it is sent, under its label.
    pub fn lines(&self) -> Vec<Option<String>> {
        let words: Vec<Option<&str>> = (0..self.of.len()).map(|n| self.typed(n)).collect();
        brief::said(&self.of, &self.picked, &words)
    }

    /// The reply, as it is sent.
    pub fn text(&self) -> String {
        if self.of.is_empty() {
            let one = || self.one.as_deref().unwrap_or_default().trim();
            return self.typed(0).unwrap_or_else(one).to_owned();
        }
        self.lines()
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Untick everything; the owner's own words stay.
    pub fn untick(&mut self) {
        self.one = None;
        self.picked.fill(None);
        self.asks = None;
        self.key = None;
        self.shut = None;
        self.at = self.at.min(self.of.len());
        if !self.of.is_empty() {
            self.at = (0..self.of.len())
                .find(|n| !self.given(*n))
                .unwrap_or(self.of.len());
        }
    }

    /// The same, with no question marked: an answer that was sent, taken up again.
    pub fn done(mut self) -> Reply {
        if self.full() {
            self.at = self.of.len();
        }
        self.key = None;
        self.shut = None;
        self
    }

    /// Follow the questions as they are asked now: an answer stays with its question where that is
    /// still asked with the same answers, else a tick goes and the owner's words are kept apart.
    /// Whether anything changed.
    pub fn fit(&mut self, parts: &[BriefPart]) -> bool {
        if self.of == parts {
            return false;
        }
        let marked = self.of.get(self.at).cloned();
        let was = std::mem::take(&mut self.of);
        let questions = |of: &[BriefPart]| -> Vec<Option<BriefPart>> {
            match of.is_empty() {
                true => vec![None],
                false => of.iter().cloned().map(Some).collect(),
            }
        };
        let mut picked = std::mem::take(&mut self.picked);
        picked.resize(was.len().max(1), None);
        let ticked = picked.iter().filter(|p| p.is_some()).count();
        let mut old: Vec<(Option<BriefPart>, Option<usize>, Input)> = questions(&was)
            .into_iter()
            .zip(picked)
            .zip(std::mem::take(&mut self.words))
            .map(|((q, p), w)| (q, p, w))
            .collect();
        old.extend(std::mem::take(&mut self.gone).into_iter().map(|(q, t)| {
            let mut w = Input::default();
            w.set(&t);
            (q, None, w)
        }));
        self.of = parts.to_vec();
        for q in questions(parts) {
            let found = old.iter().position(|(o, ..)| same(o, &q));
            let (_, p, w) = found.map_or((None, None, Input::default()), |at| old.remove(at));
            if !parts.is_empty() {
                self.picked.push(p);
            }
            self.words.push(w);
        }
        let lost = old
            .into_iter()
            .filter(|(_, _, w)| !w.text.trim().is_empty());
        self.gone = lost.map(|(q, _, w)| (q, w.text)).collect();
        if !parts.is_empty() {
            self.one = None;
        }
        if self.picked.iter().filter(|p| p.is_some()).count() != ticked || parts.is_empty() {
            self.asks = None;
        }
        self.key = None;
        self.shut = None;
        let still = parts.iter().position(|p| same(&Some(p.clone()), &marked));
        let first = || (0..parts.len()).find(|n| !self.given(*n));
        self.at = still.or_else(first).unwrap_or(parts.len());
        true
    }

    /// What its row says while the cursor is elsewhere.
    pub fn unsent(&self) -> String {
        if !self.has_picks() {
            return "your words, not sent".into();
        }
        let n = self.answers();
        let s = if n == 1 { "" } else { "s" };
        format!("{n} answer{s}, not sent")
    }
}

/// What of a decision's answers its block shows.
pub(super) struct Shown {
    pub reply: Reply,
    /// They came back and the cursor landed here by itself: `tab` takes them up.
    pub waiting: bool,
    /// Words are being typed at the marked question.
    pub writing: bool,
    /// The y/n under them, while it is asked.
    pub asked: bool,
}

impl State {
    /// The decision or session the cursor is on, as its answers are kept.
    pub(super) fn here(&self) -> Option<i64> {
        if let Some(c) = &self.card {
            return Some(c.id);
        }
        match self.page.as_ref()?.cursor.as_ref()? {
            Sel::Session(s) => self.says.get(s).copied(),
            _ => None,
        }
    }

    /// The answers given where the cursor is.
    pub(super) fn reply(&self) -> Option<&Reply> {
        self.replies.get(&self.here()?).filter(|r| !r.is_empty())
    }

    /// What `enter` would send of them.
    pub fn reply_text(&self) -> String {
        self.reply().map(Reply::text).unwrap_or_default()
    }

    /// Whether the owner's own words are kept for `id`.
    pub(super) fn has_words(&self, id: i64) -> bool {
        self.replies.get(&id).is_some_and(Reply::has_words)
    }

    /// The answers for `id` that came back, while they are not taken up.
    pub(super) fn waiting(&self, id: i64) -> Option<&Reply> {
        let r = self.returned.get(&id)?;
        let up = self.replies.get(&id).is_some_and(|r| !r.is_empty());
        (!up && self.field != Some(Field::Say(id))).then_some(&r.words.reply)
    }

    /// Take up the answers for `id` that came back. Whether there were any.
    pub(super) fn take_up(&mut self, id: i64) -> bool {
        let Some(r) = self.waiting(id).cloned() else {
            return false;
        };
        self.replies.insert(id, r.done());
        true
    }

    /// Forget the answers for `id`, those that came back too.
    pub(super) fn forget(&mut self, id: i64) {
        self.replies.remove(&id);
        self.returned.remove(&id);
        if self.field == Some(Field::Say(id)) {
            self.field = None;
        }
    }

    /// The words being typed at a question or to a session, and that session's id.
    pub fn saying(&self) -> Option<(&Input, &str)> {
        let Some(Field::Say(id)) = self.field else {
            return None;
        };
        let r = self.replies.get(&id)?;
        Some((r.words.get(r.at)?, r.item.session_id.as_str()))
    }

    /// The text that is being typed. (With nothing being typed, one that goes nowhere.)
    pub fn typing_mut(&mut self) -> &mut Input {
        let words = match self.field {
            Some(Field::Say(id)) => (self.replies.get_mut(&id)).and_then(|r| r.words.get_mut(r.at)),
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
        if st.answer_of(id).is_some() || st.returned.get(&id).is_some_and(|r| r.more) {
            return Vec::new();
        }
        match self.card_brief() {
            Some((_, b)) if matches!(b.rec, Rec::Parts) => b.parts,
            _ => Vec::new(),
        }
    }

    /// Keep the open decision's answers with its questions as they are asked now.
    pub(in crate::fleet::view) fn reply_fit(&mut self, now: Instant) {
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return;
        };
        // One that is no longer listed asks nothing any more: its words stay as they are.
        if !self.assistant.replies.contains_key(&id) || self.assistant.card_item().is_none() {
            return;
        }
        let parts = self.reply_parts();
        let Some((_, b)) = self.card_brief() else {
            return;
        };
        let st = &mut self.assistant;
        let writing = st.field == Some(Field::Say(id));
        let Some(r) = st.replies.get_mut(&id) else {
            return;
        };
        let (marked, before) = (r.of.get(r.at).cloned(), r.asks.clone());
        if !r.fit(&parts) {
            return;
        }
        let moved = !same(&marked, &r.of.get(r.at).cloned());
        let r = r.clone();
        if writing && moved {
            st.field = None;
        }
        let asked = st.confirm.as_ref().is_some_and(|c| c.id == id);
        if asked {
            st.confirm = None;
        }
        let asks = self.reply_asks(&r, &b);
        if let Some(r) = self.assistant.replies.get_mut(&id) {
            let kept = r.asks.is_some();
            r.asks_now(asks.or(before.filter(|_| kept)));
        }
        if asked || (writing && moved) {
            self.set_status("the questions changed: look again", false, now);
        }
    }

    /// The answers of the open decision to change: none yet are begun.
    pub(super) fn reply_mut(&mut self) -> Option<&mut Reply> {
        let id = self.assistant.here()?;
        self.assistant.take_up(id);
        if !self.assistant.replies.contains_key(&id) {
            let item = self.page_item(id)?;
            let of = self.reply_parts();
            self.assistant.replies.insert(id, Reply::new(item, of));
        }
        self.assistant.replies.get_mut(&id)
    }

    /// What sending the answers `r` would do, when it must be asked first. The owner's own words
    /// are not screened, only what is ticked.
    pub(super) fn reply_asks(&self, r: &Reply, b: &Brief) -> Option<Asks> {
        let card = self.assistant.card.as_ref()?;
        let i = self.assistant.card_item()?;
        let peek = item_peek(&i, card.peek.as_ref());
        if !r.of.is_empty() {
            let picks = r.screened();
            // The owner's own words alone never ask.
            picks.iter().any(Option::is_some).then_some(())?;
            return brief::confirm_built(&i, peek, b, &picks);
        }
        let text = r.text();
        let open = self.assistant_open_of(&i);
        let offered = |t: &str| {
            super::is_a_pick(&i, card.peek.as_ref(), t)
                || (self.assistant.card_picks(&i, open.as_ref(), None).0.iter())
                    .any(|a| answer_key(a) == answer_key(t))
        };
        let ticked = r.typed(0).is_none() && r.one.is_some();
        if text.is_empty() || !(ticked || offered(&text)) {
            return None;
        }
        let guess = b.guess && matches!(&b.rec, Rec::Say(t) if *t == text);
        brief::confirm_one(&i, peek, &text, usize::from(guess))
    }

    /// [`App::reply_asks`] of what `enter` sends now: as it was when it was ticked, or as it is.
    pub(super) fn send_asks(&self) -> Option<Asks> {
        let r = self.assistant.reply()?;
        let (_, b) = self.card_brief()?;
        let stale = match r.of.is_empty() {
            true => r.typed(0).is_some(),
            false => r.asks_for != r.screened(),
        };
        let kept = r.asks.clone().filter(|_| !stale);
        kept.or_else(|| self.reply_asks(r, &b))
    }

    /// The answers of decision `i` as its block shows them.
    pub(super) fn shown_of(&self, i: &AItem, b: &Brief) -> Shown {
        let st = &self.assistant;
        let on = st.here() == Some(i.id);
        let waiting = st.waiting(i.id);
        let mut reply = (st.replies.get(&i.id).filter(|_| waiting.is_none()))
            .or(waiting)
            .cloned()
            .unwrap_or_else(|| Reply::new(i.clone(), Vec::new()));
        let parts = match b.rec {
            Rec::Parts if !st.returned.get(&i.id).is_some_and(|r| r.more) => &b.parts[..],
            _ => &[],
        };
        reply.fit(parts);
        if waiting.is_some() {
            reply = reply.done();
        }
        Shown {
            waiting: waiting.is_some(),
            writing: on && st.field == Some(Field::Say(i.id)),
            asked: st.confirm.as_ref().is_some_and(|c| c.id == i.id),
            reply,
        }
    }

    /// `space`: write at the question the keys are on, or to the session under the cursor.
    pub(super) fn say_open(&mut self) {
        self.help = false;
        if self.assistant.card.is_none() {
            self.say_item();
        }
        let Some(id) = self.assistant.here() else {
            return;
        };
        let Some(r) = self.reply_mut() else {
            return;
        };
        if r.at >= r.words.len() {
            r.at = r.words.len() - 1;
        }
        let (at, kept) = (r.at, r.gone.last().map(|(_, t)| t.clone()));
        if let Some(t) = kept.filter(|_| r.typed(at).is_none()) {
            // `ctrl+y` puts words back whose question went.
            r.words[at].offer(&t);
        }
        self.assistant.field = Some(Field::Say(id));
        self.fresh_completions();
        // A hint about what was there before is done with.
        if self.status.as_ref().is_some_and(|s| !s.error) {
            self.status = None;
        }
        self.part_in_sight();
    }

    /// How many characters a row of what is being typed holds.
    pub(in crate::fleet::view) fn typing_room(&self) -> usize {
        if self.assistant.on_line() {
            return crate::fleet::view::ui::input_room(self.width);
        }
        let width = self.width as usize;
        let place = if self.assistant.card_open() {
            super::parts::Place::on_card(width)
        } else {
            super::parts::Place::on_page(super::page::page_width(width))
        };
        place.typing_room()
    }

    /// Words put back from a question that went are no longer kept apart.
    pub(in crate::fleet::view) fn say_edited(&mut self) {
        let Some(Field::Say(id)) = self.assistant.field else {
            return;
        };
        if let Some(r) = self.assistant.replies.get_mut(&id) {
            if let Some(w) = r.words.get(r.at).map(|w| w.text.clone()) {
                r.gone.retain(|(_, t)| !w.contains(t.trim()));
            }
        }
        self.part_in_sight();
    }

    /// The item of the view's own that stands for the session under the cursor.
    fn say_item(&mut self) {
        let st = &self.assistant;
        let Some(p) = &st.page else {
            return;
        };
        let Some(Sel::Session(sid)) = p.cursor.clone() else {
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
        st.replies.insert(id, Reply::new(item, Vec::new()));
    }

    /// `esc` with nothing being typed: untick what is ticked, and never a word of the owner's.
    /// Whether that was what the key did.
    pub(super) fn reply_esc(&mut self, now: Instant) -> bool {
        let again = std::mem::take(&mut self.assistant.leaving);
        let Some(id) = self.assistant.here() else {
            return false;
        };
        let Some(r) = self.assistant.replies.get_mut(&id) else {
            return false;
        };
        if r.has_picks() {
            r.untick();
            if !r.has_words() {
                self.assistant.forget(id);
            }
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

    /// `ctrl+c`: clear the words that are being typed or are at the marked question, else all of
    /// what is given here. Whether there was anything.
    pub(super) fn reply_clear(&mut self) -> bool {
        let Some(id) = self.assistant.here() else {
            return false;
        };
        let st = &mut self.assistant;
        let writing = st.field == Some(Field::Say(id));
        if writing {
            st.field = None;
        }
        let Some(r) = st.replies.get_mut(&id) else {
            return writing;
        };
        let at = r.at;
        if writing || r.typed(at).is_some() {
            if let Some(w) = r.words.get_mut(at) {
                w.clear();
            }
            r.at = if r.of.is_empty() || !r.full() {
                at
            } else {
                r.of.len()
            };
            if r.is_empty() {
                st.forget(id);
            }
            return true;
        }
        if r.is_empty() {
            return false;
        }
        st.forget(id);
        true
    }

    /// `enter` before anything is sent: whether what is given goes now. With questions left it
    /// goes on to the next, or says how many there are; only the owner's own words go without
    /// the rest, and never from where they are typed.
    pub(super) fn reply_ready(&mut self, now: Instant) -> bool {
        let writing = self.assistant.writing();
        let Some(id) = self.assistant.here() else {
            return true;
        };
        let Some(r) = self.assistant.replies.get_mut(&id) else {
            return true;
        };
        if r.full() || r.of.is_empty() || r.answers() == 0 {
            if !r.of.is_empty() && r.full() {
                r.at = r.of.len();
            }
            return true;
        }
        let left = r.left();
        if r.given(r.at) {
            r.at = r.next();
            self.assistant.field = None;
            self.assistant.enter_after = Some((
                now + OWN_MOVE_FOR,
                "the next question: press again to go on",
            ));
            self.part_in_sight();
            return false;
        }
        if !writing && r.has_typed() {
            return true;
        }
        self.assistant.field = None;
        let s = if left == 1 { "" } else { "s" };
        self.set_status(format!("{left} question{s} left to answer"), false, now);
        false
    }

    /// Whether this `enter` is the second press of the one that went on to the next question or
    /// started new work: dropped, and said.
    pub(super) fn enter_too_soon(&mut self, now: Instant) -> bool {
        let Some((until, why)) = self.assistant.enter_after.filter(|(t, _)| now < *t) else {
            self.assistant.enter_after = None;
            return false;
        };
        self.assistant.enter_after = Some((until.max(now + REPEAT_GAP), why));
        self.set_status(why, false, now);
        true
    }

    /// The answers given where the cursor is, off their decision and on their way.
    pub(super) fn reply_words(&mut self, item: &AItem, text: String) -> Words {
        let id = item.id;
        self.assistant.field = None;
        let reply = self.assistant.replies.remove(&id);
        Words {
            reply: (reply.filter(|r| r.text() == text))
                .unwrap_or_else(|| Reply::own(item.clone(), &text)),
            text,
        }
    }

    /// The questions, from 1, that `enter` would send without an answer.
    pub(super) fn questions_left(&self) -> Vec<usize> {
        let r = self.assistant.reply();
        r.map_or_else(Vec::new, |r| {
            (0..r.words.len())
                .filter(|n| !r.given(*n))
                .map(|n| n + 1)
                .collect()
        })
    }

    /// Whether the session under the cursor can be written to.
    pub(super) fn session_can_say(&self) -> bool {
        let st = &self.assistant;
        let on = |p: &super::page::Page| matches!(p.cursor, Some(Sel::Session(_)));
        if st.card.is_some() || !st.page.as_ref().is_some_and(on) {
            return false;
        }
        let out = st.here().and_then(|id| st.answer_of(id));
        out.is_none_or(|a| matches!(a.way, Way::Sent { .. }))
    }
}
