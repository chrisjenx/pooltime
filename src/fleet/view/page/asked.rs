//! What other sessions wait for, answered on the page itself: a question dialog, one question after
//! the other with one reply at the end, and a permission prompt, by the rules of [`allow`].
//!
//! An answer goes to the very dialog or prompt that was read, by its id, and into a dialog only where
//! its machine finds the same words there as the owner had before them. It is sent under one id, so
//! that it arrives once however often it is tried.
//!
//! [`allow`]: super::super::allow

use std::collections::{BTreeSet, HashSet};
use std::time::{Duration, Instant};

use pooltime_plugin::{Belongs, Peek, Question, Shown as File};
use serde_json::Map;

use super::super::allow;
use super::super::app::{within, App};
use super::super::input::Input;
use super::super::model::{needs_input, plain};
use super::{data, pictures, put_back, Held, HeldState, Key, Lists, Send, Spot, AGAIN};
use crate::fleet::claude::peek::HIDDEN;
use crate::fleet::claude::unwritten::is_stand_in;
use crate::fleet::dialog::{distinct, DialogAnswer, Shown, ShownOption};
use crate::fleet::list;
use crate::fleet::proto::{capability, server_capability, FleetSession};
use crate::fleet::retry;
use crate::fleet::view::route;

/// So long after an answer the fleet's list may not know of it.
const SETTLES: Duration = Duration::from_secs(10);

/// A dialog as its session's machine showed it, and how far the owner got with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Asks {
    session: String,
    questions: Vec<Question>,
    steps: Vec<Step>,
    /// The question that is open.
    step: usize,
    /// It can take an answer from here now.
    pub here: bool,
    /// Not all of it can be shown here, or told apart.
    pub only_there: bool,
    /// What its session said that belongs to each question. `None`: not read yet.
    belongs: Option<Vec<Belongs>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Step {
    ticks: BTreeSet<usize>,
    /// Own words that were begun, while another question is open or a choice was taken instead.
    draft: String,
    given: Option<Given>,
    /// The words that stood there when it was opened last.
    began: String,
}

/// The answer to one question: the options, from 1, and own words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Given {
    pub picked: Vec<usize>,
    pub words: Option<String>,
}

/// An answer to a whole dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub session: String,
    pub dialog: String,
    pub send_id: String,
    pub answers: Vec<DialogAnswer>,
    /// What the owner had before them.
    pub shown: Vec<Shown>,
    /// The same in a line.
    pub text: String,
}

/// How reading a dialog goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Reading {
    Asked,
    Failed(String, Instant),
}

/// What came of handing a dialog's answer over.
#[derive(Clone, Debug, PartialEq)]
pub enum Came {
    Taken,
    /// The dialog is over, and this is not what ended it.
    Over(String),
    /// It would be refused every time.
    Refused(String),
    /// Try again. `maybe`: it may be there already.
    Later {
        maybe: bool,
    },
}

/// The options `picked` by their numbers, and own words after them: `1, 2 and your words`.
pub fn numbers(picked: impl Iterator<Item = usize>, words: bool) -> String {
    let mut all: Vec<String> = picked.map(|n| n.to_string()).collect();
    all.extend(words.then(|| "your words".to_owned()));
    match all.split_last() {
        Some((last, before)) if !before.is_empty() => format!("{} and {last}", before.join(", ")),
        _ => all.concat(),
    }
}

/// What a dialog's question asks in a line, and what it says besides.
pub fn title_of(text: &str) -> (String, String) {
    let lines: Vec<&str> = text.trim().lines().collect();
    let last = lines.len().saturating_sub(1);
    let at = match lines.get(last) {
        Some(l) if l.trim_end().ends_with('?') => last,
        _ => 0,
    };
    let rest = lines.iter().enumerate().filter(|(i, _)| *i != at);
    let rest: Vec<&str> = rest.map(|(_, l)| *l).collect();
    let title = lines.get(at).copied().unwrap_or_default();
    (plain(title), rest.join("\n").trim().to_owned())
}

impl Asks {
    pub fn new(session: &str, questions: Vec<Question>, here: bool) -> Asks {
        let apart = |q: &Question| {
            let mut seen = BTreeSet::new();
            let one = |l: &str| !l.trim().is_empty() && seen.insert(l.to_owned());
            q.options.iter().map(|o| o.label.as_str()).all(one)
        };
        // A preview is a picture of its own beside the options, which has no place here.
        let whole = |q: &Question| q.options.iter().all(|o| o.preview.is_none());
        Asks {
            session: session.to_owned(),
            only_there: !distinct(&questions) || !questions.iter().all(|q| apart(q) && whole(q)),
            steps: vec![Step::default(); questions.len()],
            questions,
            step: 0,
            here,
            belongs: None,
        }
    }

    /// Its first question, as far as that tells one dialog from another.
    fn first(&self) -> String {
        let first = self.questions.first();
        first.map_or(String::new(), |q| plain(&q.question))
    }

    /// Whether it can be answered on the page.
    pub fn takes(&self) -> bool {
        self.here && !self.only_there
    }

    /// Whether it is drawn with its choices: also while its machine takes no answer for a moment.
    pub fn whole(&self) -> bool {
        !self.only_there
    }

    /// The place of the open question, of how many.
    pub fn place(&self) -> (usize, usize) {
        (self.step + 1, self.questions.len())
    }

    /// Whether another question opens after this one: the answers go together after the last.
    pub fn more(&self) -> bool {
        let mut all = self.steps.iter().enumerate();
        all.any(|(i, s)| i != self.step && s.given.is_none())
    }

    fn open(&self) -> &Question {
        &self.questions[self.step]
    }

    pub fn options(&self) -> usize {
        self.open().options.len()
    }

    /// The options that are ticked, where the open question takes several.
    pub fn ticks(&self) -> Option<&BTreeSet<usize>> {
        let several = self.open().multi_select;
        several.then_some(&self.steps[self.step].ticks)
    }

    pub fn tick(&mut self, n: usize) {
        let ticks = &mut self.steps[self.step].ticks;
        if !ticks.remove(&n) {
            ticks.insert(n);
        }
    }

    /// What belongs to the open question.
    pub fn belongs(&self) -> Option<&Belongs> {
        self.belongs.as_ref()?.get(self.step)
    }

    /// What belongs to the open question to be opened: its pictures, or its other files.
    pub fn files(&self, pictures: bool) -> Vec<&File> {
        let all = self.belongs().into_iter().flat_map(|b| &b.shown);
        // One that only GitHub has is a page there.
        let is = |f: &&File| !f.target.contains("://") && pictures::kind(&f.target).is_some();
        all.filter(|f| is(f) == pictures).collect()
    }

    /// Whether something of what is open is hidden from every view.
    pub fn hides(&self) -> bool {
        let q = self.open();
        if self.belongs().is_some_and(|b| b.said.contains(HIDDEN)) {
            return true;
        }
        let options = q.options.iter();
        let mut all = options.flat_map(|o| [Some(o.label.as_str()), o.description.as_deref()]);
        q.question.contains(HIDDEN) || all.any(|t| t.is_some_and(|t| t.contains(HIDDEN)))
    }

    /// The open question as the page draws one of the list's.
    pub fn question(&self) -> list::Question {
        let q = self.open();
        let (text, detail) = title_of(&q.question);
        let option = |o: &pooltime_plugin::QuestionOption| list::Choice {
            label: o.label.clone(),
            text: o.description.clone().unwrap_or_default(),
            more: Map::new(),
        };
        list::Question {
            text,
            options: q.options.iter().map(option).collect(),
            pick: None,
            why: String::new(),
            detail,
            pictures: Vec::new(),
            run: None,
            kind: String::new(),
            for_good: false,
            request: None,
            stage: None,
            yes: None,
            at: 0,
            answer: None,
            taken_at: None,
            settled_at: None,
            areas: Default::default(),
            rule: None,
            session: None,
            settled: None,
            more: Map::new(),
        }
    }

    /// The label of option `n` of the open question.
    pub fn label(&self, n: usize) -> Option<&str> {
        let o = self.open().options.get(n.checked_sub(1)?)?;
        Some(&o.label)
    }

    fn said(&self, i: usize) -> Option<String> {
        let g = self.steps[i].given.as_ref()?;
        let options = &self.questions[i].options;
        let labels = g.picked.iter().filter_map(|n| options.get(n - 1));
        let all = labels.map(|o| o.label.as_str()).chain(g.words.as_deref());
        Some(all.map(plain).collect::<Vec<_>>().join(", "))
    }

    /// The other questions that have their answer: the place of each, what it asks and the answer.
    pub fn answered(&self) -> Vec<(usize, String, String)> {
        let all = (0..self.questions.len()).filter(|i| *i != self.step);
        let one = |i: usize| Some((i, title_of(&self.questions[i].question).0, self.said(i)?));
        all.filter_map(one).collect()
    }

    /// Keep the answer to the open question. Whether that was the last; else the next one is open.
    fn give(&mut self, given: Given, draft: String) -> bool {
        let s = &mut self.steps[self.step];
        s.ticks = given.picked.iter().copied().collect();
        (s.given, s.draft) = (Some(given), draft);
        s.began.clear();
        let all = self.questions.len();
        let mut after = (1..all).map(|by| (self.step + by) % all);
        let next = after.find(|i| self.steps[*i].given.is_none());
        self.step = next.unwrap_or(self.step);
        next.is_none()
    }

    /// Open question `to`; what was begun in the open one is kept there. The words begun in `to`.
    fn go(&mut self, to: usize, draft: String) -> String {
        let several = self.open().multi_select;
        let s = &mut self.steps[self.step];
        // What was changed there needs its `enter` again.
        let ticks = |g: &Given| g.picked.iter().copied().eq(s.ticks.iter().copied());
        let as_given = |g: &Given| draft == s.began && (!several || ticks(g));
        if !s.given.as_ref().is_some_and(as_given) {
            s.given = None;
        }
        s.draft = draft;
        self.step = to.min(self.questions.len() - 1);
        self.begun()
    }

    /// The own words of the open question, to go on with.
    fn begun(&mut self) -> String {
        let s = &mut self.steps[self.step];
        let given = s.given.as_ref().and_then(|g| g.words.clone());
        let draft = std::mem::take(&mut s.draft);
        s.began = given.unwrap_or(draft);
        s.began.clone()
    }

    /// Everything the owner wrote in it. With `own`, what stands in the open question now is known.
    pub fn written(&self, own: bool) -> Vec<String> {
        let one = |s: &Step| {
            let given = s.given.as_ref().and_then(|g| g.words.clone());
            given.or_else(|| Some(s.draft.clone()).filter(|d| !d.is_empty()))
        };
        let all = self.steps.iter().enumerate();
        let all = all.filter(|(i, _)| !own || *i != self.step);
        all.filter_map(|(_, s)| one(s)).collect()
    }

    /// Whether something was picked or written in it.
    pub fn begun_any(&self) -> bool {
        let any = |s: &Step| s.given.is_some() || !s.ticks.is_empty() || !s.draft.is_empty();
        self.steps.iter().any(any)
    }

    fn reply(&self, session: &str, dialog: &str) -> Reply {
        let label = |q: &Question, n: &usize| q.options[n - 1].label.clone();
        let one = |(q, s): (&Question, &Step)| {
            let g = s.given.clone().unwrap_or_default();
            DialogAnswer {
                question: q.question.clone(),
                picked: g.picked.iter().map(|n| label(q, n)).collect(),
                words: g.words,
                note: None,
            }
        };
        let shown = |q: &Question| Shown {
            question: q.question.clone(),
            multi_select: q.multi_select,
            options: (q.options.iter())
                .map(|o| ShownOption {
                    label: o.label.clone(),
                    description: o.description.clone(),
                })
                .collect(),
        };
        let said = (0..self.questions.len()).filter_map(|i| self.said(i));
        Reply {
            session: session.to_owned(),
            dialog: dialog.to_owned(),
            send_id: crate::util::random_hex(16),
            answers: self.questions.iter().zip(&self.steps).map(one).collect(),
            shown: self.questions.iter().map(shown).collect(),
            text: said.collect::<Vec<_>>().join("; "),
        }
    }
}

/// What it means that an answer to a dialog ended as `e`.
pub fn came(e: &anyhow::Error) -> Came {
    let Some(r) = retry::refused(e) else {
        let never = route::transport(e).any(|e| e.is_connect() || e.is_builder());
        return Came::Later { maybe: !never };
    };
    match (r.code.as_deref(), r.status.as_u16()) {
        (Some("answered_first"), _) => Came::Over("answered in its session first".into()),
        (Some("moved_on"), _) => Came::Over("it is not open there any more".into()),
        (Some("try_again"), _) | (_, 404 | 429) => Came::Later { maybe: false },
        (_, 400..=499) => Came::Refused(r.message.clone()),
        _ => Came::Later { maybe: true },
    }
}

/// Whether an answer to a dialog that ended as `e` is to be tried again, and then whether it may have
/// arrived.
pub fn tried_again(e: &anyhow::Error) -> Option<bool> {
    match came(e) {
        Came::Later { maybe } => Some(maybe),
        _ => None,
    }
}

/// Whether the dialog that `s` is listed with starts with the question `first`.
fn asks_first(s: &FleetSession, first: &str) -> bool {
    let listed = s.info.asked.as_ref().map(|a| plain(&a.text));
    // The list has only the start of a long one, and all of what is hidden here.
    let (first, hidden) = match first.split_once(HIDDEN) {
        Some((start, _)) => (start.trim_end(), true),
        None => (first, false),
    };
    listed.is_some_and(|l| {
        !l.is_empty()
            && (first.starts_with(&l) || hidden && !first.is_empty() && l.starts_with(first))
    })
}

impl Lists {
    /// What session waited for at `key` is answered; `asks`: the dialog it was.
    pub(super) fn answered(&mut self, key: &Key, asks: Option<&Asks>, now: Instant) {
        self.just
            .retain(|_, (at, _)| within(Some(*at), now, SETTLES));
        if let Some(s) = key.session() {
            // Only one without an id of its own may be listed by another one after that.
            let first = match key {
                Key::Dialog(_, id) if is_stand_in(id) => asks.map(Asks::first),
                _ => None,
            };
            self.just.insert(s.to_owned(), (now, first));
        }
    }
}

impl App {
    /// The dialog that a session waits at, by its id.
    fn dialog_of(s: &FleetSession) -> Option<&String> {
        let i = &s.info;
        let its = i.dialog_hook.as_ref().or(i.dialog.as_ref());
        // One that another session has on its board is that one's to ask.
        its.filter(|_| needs_input(i) && !(allow::only_there(i)))
    }

    /// What the page asks for a session that waits: each prompt, its dialog, or only that it waits.
    pub(super) fn asked_of(&self, s: &FleetSession) -> Vec<Key> {
        let id = || s.info.session_id.clone();
        let hooks = self.answerable(s).then_some(&s.info.prompt_hooks);
        let hooks = hooks.into_iter().flatten();
        let mut all: Vec<Key> = hooks.map(|p| Key::Prompt(id(), p.clone())).collect();
        all.extend(Self::dialog_of(s).map(|d| Key::Dialog(id(), d.clone())));
        // It may say for a moment longer that it waits for what was just answered.
        if all.is_empty() && self.just_answered(s).is_none() {
            all.push(Key::Session(id()));
        }
        all
    }

    /// That `s` was answered here just now, with the first question of a dialog that had no id of its own.
    fn just_answered(&self, s: &FleetSession) -> Option<&Option<String>> {
        let (at, first) = self.lists.just.get(&s.info.session_id)?;
        within(Some(*at), Instant::now(), SETTLES).then_some(first)
    }

    /// Whether what `key` is of a session waits for the owner.
    pub(super) fn session_waits(&self, key: &Key) -> bool {
        let s = key.session().and_then(|id| data::session(self, id));
        let Some(s) = s.filter(|s| data::asks(self.page_read(), s)) else {
            return false;
        };
        match key {
            Key::Asked(_) | Key::Change(_) => false,
            Key::Prompt(_, id) => self.ask_waits(s, id),
            Key::Dialog(_, id) => {
                let given = self.lists.given.contains(key) || self.held(key).is_some();
                let just = self.just_answered(s).and_then(|j| j.as_ref());
                let same = just.is_some_and(|first| asks_first(s, first));
                !given && !same && Self::dialog_of(s) == Some(id)
            }
            Key::Session(_) => self.asked_of(s).contains(key),
        }
    }

    /// Whether a hook waits beside the dialog `id` of `s` that takes an answer from here.
    fn dialog_takes(&self, s: &FleetSession, id: &str) -> bool {
        let server = self.snap.server_capabilities.iter();
        let mut machine = self.snap.machines.iter().filter(|m| m.name == s.machine);
        let here = s.offline_since.is_none() && s.info.moving.is_none();
        here && s.info.dialog_hook.as_deref() == Some(id)
            && server
                .clone()
                .any(|c| c == server_capability::REPLY_AS_SHOWN)
            && machine.any(|m| {
                m.capabilities
                    .iter()
                    .any(|c| c == capability::SHOWN_ANSWERS)
            })
    }

    /// Whether the dialog `key` can be answered from here, as far as the list tells.
    pub(super) fn dialog_here(&self, key: &Key) -> bool {
        let Key::Dialog(session, id) = key else {
            return false;
        };
        data::session(self, session).is_some_and(|s| self.dialog_takes(s, id))
    }

    /// Keep what is known of the dialogs with the fleet's list: whether they still take an answer, and
    /// what the open one asks where the list has that.
    pub(super) fn dialogs_sync(&mut self) {
        let listed = |k: &Key| match k {
            Key::Dialog(_, id) => {
                let mut all = self.snap.sessions.iter();
                all.any(|s| Self::dialog_of(s) == Some(id) || s.info.dialog.as_ref() == Some(id))
            }
            _ => false,
        };
        let given = self.lists.given.iter().filter(|k| listed(k));
        let given: HashSet<Key> = given.cloned().collect();
        let open = self.lists.page.as_ref().and_then(|p| p.open_question());
        let open = open.filter(|k| self.dialog_here(k)).cloned();
        let known = open.and_then(|k| {
            let s = data::session(self, k.session()?)?;
            let q = s.info.question.clone();
            let q = q.filter(|q| !q.questions.is_empty())?;
            match &k {
                Key::Dialog(s, id) if *id == q.tool_use_id => {
                    Some((k.clone(), Asks::new(s, q.questions, true)))
                }
                _ => None,
            }
        });
        let words = self.lists.page.as_ref().map(|p| &p.words);
        let asks = words.into_iter().flat_map(|w| w.asks.keys());
        let here: Vec<(Key, bool)> = asks.map(|k| (k.clone(), self.dialog_here(k))).collect();
        self.lists.given = given;
        let Some(p) = &mut self.lists.page else {
            return;
        };
        for (key, here) in here {
            if let Some(a) = p.words.asks.get_mut(&key) {
                a.here = here;
            }
        }
        if let Some((key, asks)) = known.filter(|(k, _)| !p.words.asks.contains_key(k)) {
            // Its choices came up only now.
            if p.open_question() == Some(&key) {
                p.came_up = Some(Instant::now());
            }
            p.words.asks.insert(key, asks);
        }
    }

    /// The dialogs that an answer was begun for on a list's page, or is held.
    pub(in crate::fleet::view) fn page_begun(&self) -> HashSet<String> {
        let page = self.lists.page.as_ref();
        let words = self.lists.words.values().chain(page.map(|p| &p.words));
        let id = |k: &Key| match k {
            Key::Dialog(_, id) => Some(id.clone()),
            _ => None,
        };
        let mut all: HashSet<String> = HashSet::new();
        for w in words {
            let picked = w.asks.iter().filter(|(_, a)| a.begun_any());
            all.extend(picked.filter_map(|(k, _)| id(k)));
            let own = w.own.iter().filter(|(_, i)| !i.is_empty());
            all.extend(own.filter_map(|(k, _)| id(k)));
        }
        all.extend(self.lists.held.iter().filter_map(|h| id(&h.key)));
        if let Some(Spot::Choice(k, _)) = page.map(|p| &p.at) {
            all.extend(id(k));
        }
        all
    }

    /// Dialogs that go by another id by now: their calls were written meanwhile, and until then an id of
    /// pooltime's own stood in. All that was begun or is held goes on under the new one.
    pub(super) fn dialogs_renamed(&mut self) {
        let page = self.lists.page.as_ref();
        let words = self.lists.words.values().chain(page.map(|p| &p.words));
        let begun = words.flat_map(|w| &w.asks);
        let begun = begun.filter_map(|(k, a)| match k {
            Key::Dialog(s, id) => Some((s.clone(), id.clone(), a.first())),
            _ => None,
        });
        let held = self.lists.held.iter().filter_map(|h| match &h.key {
            Key::Dialog(s, id) => Some((s.clone(), id.clone(), h.asks.as_ref()?.first())),
            _ => None,
        });
        // One that nobody read yet has only its row; one that has its answer stays what it was.
        let waits = |p: &'_ super::Page, r: &super::Row| !p.told.contains_key(&r.key);
        let rows = page
            .into_iter()
            .flat_map(|p| p.rows.iter().filter(move |r| waits(p, r)));
        let rows = rows.filter_map(|r| match &r.key {
            Key::Dialog(s, id) => Some((s.clone(), id.clone(), r.title.clone())),
            _ => None,
        });
        let mut all: Vec<_> = begun.chain(held).chain(rows).collect();
        all.retain(|(_, id, _)| is_stand_in(id) && !self.dialog_listed(id));
        for (session, was, first) in all {
            let s = data::session(self, &session).filter(|s| asks_first(s, &first));
            let id = s.and_then(Self::dialog_of).filter(|id| !is_stand_in(id));
            let Some(id) = id.cloned() else {
                continue;
            };
            let (old, new) = (Key::Dialog(session.clone(), was), Key::Dialog(session, id));
            for h in self.lists.held.iter_mut().filter(|h| h.key == old) {
                h.key = new.clone();
            }
            self.lists
                .words
                .values_mut()
                .for_each(|w| w.goes_by(&old, &new));
            if let Some(p) = &mut self.lists.page {
                p.goes_by(&old, &new);
            }
        }
    }

    /// Whether a session is listed with what `key` is of it, answered or not.
    pub(super) fn still_listed(&self, key: &Key) -> bool {
        matches!(key, Key::Dialog(_, id) if self.dialog_listed(id))
    }

    /// Whether a session is listed with the dialog `id`.
    pub(super) fn dialog_listed(&self, id: &str) -> bool {
        let is = |d: &Option<String>| d.as_deref() == Some(id);
        let mut all = self.snap.sessions.iter();
        all.any(|s| is(&s.info.dialog) || is(&s.info.dialog_hook))
    }

    /// An answer that `key`'s session can't take now goes nowhere, and says so. Whether it can.
    pub(super) fn dialog_ready(&mut self, key: &Key, now: Instant) -> bool {
        let Some(p) = &mut self.lists.page else {
            return false;
        };
        let takes = p.asks(key).is_none_or(Asks::takes);
        if !takes {
            p.note(
                "not sent: its session takes no answer from here right now",
                now,
            );
        }
        takes
    }

    /// The dialog to read now, with its session: the open one, once.
    pub(in crate::fleet::view) fn dialog_wanted(
        &mut self,
        now: Instant,
    ) -> Option<(String, String)> {
        let key = self.lists.page.as_ref()?.open_question()?.clone();
        if !self.dialog_here(&key) {
            return None;
        }
        let Key::Dialog(session, id) = &key else {
            return None;
        };
        let (session, id) = (session.clone(), id.clone());
        let p = self.lists.page.as_mut()?;
        let waits = match p.reading.get(&key) {
            None => false,
            Some(Reading::Asked) => true,
            Some(Reading::Failed(_, at)) => within(Some(*at), now, AGAIN),
        };
        let known = p.words.asks.get(&key);
        if waits || known.is_some_and(|a| a.belongs.is_some()) {
            return None;
        }
        p.reading.insert(key, Reading::Asked);
        Some((session, id))
    }

    /// What the dialog `id` of `session` asks and what belongs to it, or why that couldn't be read.
    pub(in crate::fleet::view) fn dialog_read(
        &mut self,
        session: &str,
        id: &str,
        got: Result<Peek, String>,
        now: Instant,
    ) {
        let key = Key::Dialog(session.to_owned(), id.to_owned());
        let here = self.dialog_here(&key);
        let Some(p) = &mut self.lists.page else {
            return;
        };
        // One that wasn't written yet has another id once it is; its words are compared anyway.
        let q = got.and_then(|peek| match peek.question {
            Some(q) if q.tool_use_id == id || is_stand_in(id) => Ok((q, peek.belongs)),
            _ => Err("its session doesn't show it yet".to_owned()),
        });
        match q {
            Ok((q, _)) if q.questions.is_empty() => {
                let why = "it asks nothing that can be read".to_owned();
                p.reading.insert(key, Reading::Failed(why, now));
            }
            Ok((q, belongs)) => {
                p.reading.remove(&key);
                if let Some(a) = p.words.asks.get_mut(&key) {
                    // Its choices were there before: they move down, under the cursor.
                    let same = q.questions.iter().map(|q| &q.question);
                    let same = same.eq(a.questions.iter().map(|q| &q.question));
                    let belongs = if same { belongs } else { Vec::new() };
                    let moves = !belongs.is_empty();
                    a.belongs = Some(belongs);
                    if moves && p.open_question() == Some(&key) {
                        p.came_up = Some(now);
                    }
                    return;
                }
                let mut asks = Asks::new(session, q.questions, here);
                asks.belongs = Some(belongs);
                p.words.asks.insert(key.clone(), asks);
                // It came up only now.
                if p.open_question() == Some(&key) {
                    match p.at == Spot::Question(key.clone()) && p.find.is_none() {
                        true => self.open_question(key, now),
                        false => p.came_up = Some(now),
                    }
                }
            }
            Err(why) => {
                p.reading.insert(key, Reading::Failed(why, now));
            }
        }
    }

    /// Answer the open question of the dialog `key`: the next one opens, and after the last the reply
    /// goes.
    pub(super) fn answer_dialog(&mut self, key: &Key, given: Given, now: Instant) {
        let (Key::Dialog(session, id), Some(p)) = (key, &mut self.lists.page) else {
            return;
        };
        if p.open_question() != Some(key) || !p.asks(key).is_some_and(Asks::takes) {
            return;
        }
        let own = p.words.own.remove(key).unwrap_or_default();
        let asks = p.words.asks.get_mut(key).expect("it was read");
        if !asks.give(given, own.text) {
            let begun = asks.begun();
            p.words.own.insert(key.clone(), written(&begun));
            p.all.remove(key);
            self.open_question(key.clone(), now);
            return;
        }
        let asks = p.words.asks.remove(key).expect("it was read");
        let list = p.list.clone();
        self.lists.held.retain(|h| h.key != *key);
        self.lists.held.push(Held {
            list,
            key: key.clone(),
            picked: None,
            words: None,
            draft: None,
            shown: serde_json::Value::Null,
            reply: Some(asks.reply(session, id)),
            asks: Some(asks),
            tried: None,
            due: now,
            state: HeldState::New,
            go: None,
            web: None,
        });
        self.close_answered(key, true, now);
    }

    /// Back to question `to` of the dialog `key`.
    pub(super) fn dialog_step(&mut self, key: &Key, to: usize, now: Instant) {
        let Some(p) = &mut self.lists.page else {
            return;
        };
        let own = p.words.own.remove(key).unwrap_or_default();
        let Some(asks) = p.words.asks.get_mut(key) else {
            return;
        };
        let begun = asks.go(to, own.text);
        p.words.own.insert(key.clone(), written(&begun));
        p.all.remove(key);
        self.open_question(key.clone(), now);
    }

    /// The answer `h` is held no longer: the dialog is as it was before its last question was answered.
    pub(super) fn dialog_back(&mut self, h: Held) {
        let Some(mut asks) = h.asks else {
            return;
        };
        let begun = asks.begun();
        let words = self.words_of(&h.list);
        words.own.insert(h.key.clone(), written(&begun));
        words.asks.insert(h.key, asks);
    }

    /// What came of the answer `s` to a dialog.
    pub(super) fn dialog_sent(&mut self, s: &Send, got: anyhow::Result<u64>, now: Instant) {
        // An answer given since is another one; the same one's dialog may have another id by now.
        let id = |r: &Option<Reply>| r.as_ref().map(|r| r.send_id.clone());
        let mut held = self.lists.held.iter();
        let Some(i) = held.position(|h| h.reply.is_some() && id(&h.reply) == id(&s.reply)) else {
            return;
        };
        let gone = match s.key.session() {
            Some(id) => data::session(self, id).is_none(),
            None => true,
        };
        let came = match got.as_ref().map_or_else(came, |_| Came::Taken) {
            Came::Later { .. } if gone && s.tried.is_none() => {
                Came::Over("its session is gone".into())
            }
            Came::Later { .. } if gone => {
                Came::Over("its session is gone, and may have had it".into())
            }
            came => came,
        };
        if let Came::Later { .. } = came {
            let h = &mut self.lists.held[i];
            (h.state, h.due, h.go) = (HeldState::Waiting, now + AGAIN, None);
            h.tried = s.tried;
            return;
        }
        let h = self.lists.held.remove(i);
        let text = h.reply.as_ref().map_or(String::new(), |r| r.text.clone());
        if !matches!(came, Came::Refused(_)) {
            self.lists.answered(&h.key, h.asks.as_ref(), now);
        }
        let open = self.lists.page.as_ref().is_some_and(|p| p.list == s.list);
        let told = match came {
            Came::Taken => {
                self.lists.given.insert(h.key.clone());
                (true, text)
            }
            Came::Over(why) => {
                self.lists.given.insert(h.key.clone());
                if !open {
                    let text = format!("Your answer was not used: {why}.");
                    self.set_status(text, true, now);
                }
                (false, format!("{why}: yours was not used"))
            }
            Came::Refused(why) => {
                let key = h.key.clone();
                self.dialog_back(h);
                let words = self.words_of(&s.list);
                let own = words.own.remove(&key).map(|i| i.text);
                let mut kept = own
                    .filter(|t| !t.is_empty())
                    .into_iter()
                    .collect::<Vec<_>>();
                if let Some(a) = words.asks.get_mut(&key) {
                    let more = a.written(!kept.is_empty()).into_iter();
                    let more: Vec<String> = more.collect();
                    kept.extend(more);
                    *a = Asks::new(&a.session.clone(), std::mem::take(&mut a.questions), true);
                    // The same again would be refused again.
                    a.only_there = true;
                }
                let mut text =
                    format!("Your answer was not taken: {why}. Answer it in its session.");
                if !kept.is_empty() {
                    put_back(&mut words.field, &kept.join("\n"));
                    text += " What you wrote is in the field.";
                }
                words.failed = Some(text.clone());
                if !open {
                    self.set_status(text, true, now);
                }
                self.page_sync();
                return;
            }
            Came::Later { .. } => return,
        };
        if let Some(p) = self.lists.page.as_mut().filter(|_| open) {
            p.told.insert(h.key.clone(), told);
        }
        self.page_sync();
    }

    // Permission prompts.

    /// The prompt that is open on the page: its session and its id.
    pub(in crate::fleet::view) fn page_prompt(&self) -> Option<(String, String)> {
        match self.lists.page.as_ref()?.open_question()? {
            Key::Prompt(s, id) => Some((s.clone(), id.clone())),
            _ => None,
        }
    }

    /// The open prompt was read: its row says what the session wants, and it came up only now.
    pub(in crate::fleet::view) fn page_prompt_read(&mut self) {
        let Some((session, id)) = self.page_prompt() else {
            return;
        };
        let Some(wants) = self.ask_wants(&id) else {
            return;
        };
        let read = self.page_read();
        let name = read.and_then(|r| Some(r.short(&data::session(self, &session)?.info.name)));
        let title = format!("{} {wants}", name.unwrap_or_default());
        let p = self.lists.page.as_mut().expect("it is open");
        p.came_up = Some(Instant::now());
        p.titles.insert(Key::Prompt(session, id), title);
        self.page_sync();
    }

    /// The page's cursor is what is picked under the open prompt, and the words typed there go with a
    /// Deny. An Allow that can't be picked leaves the cursor on the prompt.
    pub(super) fn prompt_follow(&mut self) {
        let Some((s, id)) = self.page_prompt() else {
            return;
        };
        let key = Key::Prompt(s, id.clone());
        let p = self.lists.page.as_ref().expect("it is open");
        let pick = p.picks(&key);
        let pick = pick.filter(|c| *c == allow::Choice::Deny || p.words.field.is_empty());
        let words = p.words.own.get(&key).cloned().unwrap_or_default();
        let can = self.ask_put(&id, pick, &words);
        let p = self.lists.page.as_mut().expect("it is open");
        if p.picks(&key) == Some(allow::Choice::Allow) && !(can && pick.is_some()) {
            p.at = Spot::Question(key);
        }
    }

    /// Before a key: what the last frame took away is not picked any more ([`allow::Ask::unseen`]).
    pub(super) fn prompt_before(&mut self) {
        let Some((s, id)) = self.page_prompt() else {
            return;
        };
        let key = Key::Prompt(s, id.clone());
        let pick = self.ask_pick(&id);
        let p = self.lists.page.as_mut().expect("it is open");
        if p.picks(&key).is_some() && pick.is_none() {
            p.at = Spot::Question(key);
        }
    }

    /// What came of an answer to a prompt, where its page is open. `still`: it waits again.
    pub(in crate::fleet::view) fn page_prompt_told(
        &mut self,
        a: &allow::Answer,
        what: &str,
        well: bool,
        still: bool,
    ) -> bool {
        let Some(sent) = self.lists.prompts.remove(&a.id) else {
            return false;
        };
        let key = Key::Prompt(a.session.clone(), a.id.clone());
        if !still {
            self.lists.answered(&key, None, Instant::now());
        }
        let name = data::session(self, &a.session).map(|s| plain(&s.info.name));
        let words = self.words_of(&sent.list);
        if let Some(w) = a.words.as_ref().filter(|_| still) {
            put_back(words.own.entry(key.clone()).or_default(), w);
        }
        let open = self.lists.page.as_mut().filter(|p| p.list == sent.list);
        let there = open.is_some();
        if let Some(p) = open {
            match still {
                true => {
                    let name = name.unwrap_or_else(|| "The session".into());
                    p.words.failed = Some(format!("{name}: {}.", what.trim_end_matches('.')));
                }
                false => {
                    p.told.insert(key, (well, what.to_owned()));
                }
            }
        }
        self.ask_sync();
        self.page_sync();
        there
    }
}

fn written(text: &str) -> Input {
    let mut i = Input::default();
    i.set(text);
    i
}
