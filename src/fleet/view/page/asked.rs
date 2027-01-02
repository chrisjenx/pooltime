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
use super::need::{self, Lost, Need, Said, Shut, Way};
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
    /// Why it can be answered only in its session, whatever its machine can do.
    pub only_there: Option<Shut>,
    /// Why nothing takes an answer from here as it is now.
    pub shut: Option<Shut>,
    /// Something was begun there before that: it stays as it is, and what is typed stays that answer.
    kept: bool,
    /// What was read of something that no dialog asks.
    said: Option<Said>,
    /// What it is about, all of it: a plan, a command. `cut`: that is only its start.
    pub detail: String,
    pub cut: bool,
    /// What its session said that belongs to each question. `None`: not read yet.
    belongs: Option<Vec<Belongs>>,
    /// It was read a while ago: its session may have written something else since, in the same few words that
    /// the fleet's list has of it.
    stale: bool,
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
    /// The dialog or plan that it answers; empty for anything else.
    pub dialog: String,
    pub way: Way,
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

/// What came of handing an answer to a session over.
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
        let fine = distinct(&questions) && questions.iter().all(|q| apart(q) && whole(q));
        Asks {
            session: session.to_owned(),
            only_there: (!fine).then_some(Shut::More),
            shut: None,
            kept: false,
            said: None,
            detail: String::new(),
            cut: false,
            steps: vec![Step::default(); questions.len()],
            questions,
            step: 0,
            here,
            belongs: None,
            stale: false,
        }
    }

    /// Something that no dialog asks.
    pub fn of_need(session: &str, q: Question, said: Said) -> Asks {
        Asks {
            said: Some(said),
            only_there: None,
            ..Asks::new(session, vec![q], true)
        }
    }

    /// What only its session can be told.
    pub fn there(session: &str, detail: String, why: Shut) -> Asks {
        Asks {
            only_there: Some(why),
            detail,
            ..Asks::new(session, vec![Question::default()], false)
        }
    }

    pub fn with_detail(self, detail: String, cut: bool) -> Asks {
        Asks {
            detail,
            cut,
            ..self
        }
    }

    /// It opens once more: what was read of it is read again.
    pub fn was_opened(&mut self) {
        self.stale = self.belongs.is_some();
    }

    pub fn with_belongs(self, belongs: Belongs) -> Asks {
        Asks {
            belongs: Some(vec![belongs]),
            ..self
        }
    }

    /// Its first question, as far as that tells one dialog from another.
    fn first(&self) -> String {
        let first = self.questions.first();
        first.map_or(String::new(), |q| plain(&q.question))
    }

    /// Whether it can be answered on the page.
    pub fn takes(&self) -> bool {
        self.here && self.only_there.is_none() && self.shut.is_none()
    }

    /// Why it can't be answered here.
    pub fn why_not(&self) -> Option<&Shut> {
        let why = self.only_there.as_ref().or(self.shut.as_ref());
        why.filter(|_| !self.kept)
    }

    /// Whether it is drawn with its choices: also while its machine takes no answer for a moment.
    pub fn whole(&self) -> bool {
        self.why_not().is_none()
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

    /// What no dialog asks: which of a session's needs it is.
    pub fn need(&self) -> Option<&Need> {
        self.said.as_ref().map(Said::need)
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn questions(&self) -> &[Question] {
        &self.questions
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
        let asks = q.question.contains(HIDDEN) || self.detail.contains(HIDDEN);
        asks || all.any(|t| t.is_some_and(|t| t.contains(HIDDEN)))
    }

    /// The open question as the page draws one of the list's.
    pub fn question(&self) -> list::Question {
        let q = self.open();
        let (text, more) = title_of(&q.question);
        let detail = match self.detail.is_empty() {
            true => more,
            false => self.detail.clone(),
        };
        let option = |o: &pooltime_plugin::QuestionOption| list::Choice {
            label: self.reads(&o.label),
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
            need: None,
            settled: None,
            more: Map::new(),
        }
    }

    /// The label of option `n` of the open question.
    pub fn label(&self, n: usize) -> Option<String> {
        let o = self.open().options.get(n.checked_sub(1)?)?;
        Some(self.reads(&o.label))
    }

    /// A choice as it is shown: one that stands in a message is Markdown.
    fn reads(&self, label: &str) -> String {
        match self.said {
            Some(_) => need::label(label),
            None => label.to_owned(),
        }
    }

    /// The questions after the open one, for a dialog that is only shown.
    pub fn others(&self) -> Vec<list::Question> {
        let all = (self.step + 1..self.questions.len()).map(|step| {
            let one = Asks {
                step,
                ..self.clone()
            };
            one.question()
        });
        all.collect()
    }

    fn said(&self, i: usize) -> Option<String> {
        let g = self.steps[i].given.as_ref()?;
        let options = &self.questions[i].options;
        let labels = g.picked.iter().filter_map(|n| options.get(n - 1));
        let all = labels.map(|o| self.reads(&o.label)).chain(g.words.clone());
        Some(all.map(|t| plain(&t)).collect::<Vec<_>>().join(", "))
    }

    /// The other questions that have their answer: the place of each, what it asks and the answer.
    pub fn answered(&self) -> Vec<(usize, String, String)> {
        let all = (0..self.questions.len()).filter(|i| *i != self.step);
        let one = |i: usize| Some((i, title_of(&self.questions[i].question).0, self.said(i)?));
        all.filter_map(one).collect()
    }

    /// Keep the answer to the open question. Whether that was the last; else the next one is open.
    pub fn give(&mut self, given: Given, draft: String) -> bool {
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

    /// The answer to what its session waits for without a dialog; `guarded`: its machine can see to it that it
    /// goes to what was shown ([`need::guards`]). `None`: too little is known of what it is for.
    pub fn reply_to(&self, guarded: bool) -> Option<Reply> {
        let (q, step) = (self.questions.first()?, self.steps.first()?);
        let given = step.given.as_ref()?;
        let picked = given
            .picked
            .first()
            .and_then(|n| q.options.get(n.checked_sub(1)?));
        let said = self.said.as_ref()?;
        let (way, answer) = said.way(
            guarded,
            picked.map(|o| o.label.as_str()),
            given.words.as_deref(),
        )?;
        Some(Reply {
            session: self.session.clone(),
            dialog: said.dialog().to_owned(),
            way,
            send_id: crate::util::random_hex(16),
            answers: vec![answer],
            shown: Vec::new(),
            text: self.said(0)?,
        })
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
            way: Way::Dialog,
            send_id: crate::util::random_hex(16),
            answers: self.questions.iter().zip(&self.steps).map(one).collect(),
            shown: self.questions.iter().map(shown).collect(),
            text: said.collect::<Vec<_>>().join("; "),
        }
    }
}

/// What it means that an answer to a session ended as `e`.
pub fn came(e: &anyhow::Error) -> Came {
    match e.downcast_ref::<Lost>() {
        Some(Lost::NotNow) => return Came::Later { maybe: false },
        Some(Lost::HalfDone) => return Came::Later { maybe: true },
        Some(Lost::Refused(why)) => return Came::Refused(why.clone()),
        Some(gone) => return Came::Over(gone.to_string()),
        None => {}
    }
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

/// So long an answer to a question in text counts as on its way into its session. One that the session still
/// waits with then is asked again, or for the second time in the same words.
const TAKES_IT: Duration = Duration::from_secs(60);
/// And so long a flag stays away that the owner wrote something to: its session takes it down, or still needs
/// them.
const SETTLES_IT: Duration = Duration::from_secs(600);

impl Lists {
    /// What `key` is has its answer `r`, or is over.
    pub(super) fn give(&mut self, key: Key, r: Option<&Reply>, now: Instant) {
        let until = match (&key, r.map(|r| &r.way)) {
            (Key::Need(_, Need::Text(_)), _) => Some(now + TAKES_IT),
            (_, Some(Way::Flag { done: false, .. })) => Some(now + SETTLES_IT),
            _ => None,
        };
        self.given.insert(key, until);
    }

    /// The answer to what `key` is was not used: should its session still wait for that, it is asked again.
    fn unused(&mut self, key: Key, now: Instant) {
        let until = matches!(key, Key::Need(..)).then(|| now + TAKES_IT);
        self.given.insert(key, until);
    }

    pub(super) fn is_given(&self, key: &Key) -> bool {
        let until = self.given.get(key);
        until.is_some_and(|until| until.is_none_or(|t| Instant::now() < t))
    }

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
            let key = |need| Key::Need(id(), need);
            all.push(match Need::of(&s.info) {
                // Its flag has the owner's words already: what it writes to them is the next thing.
                Some(need @ Need::Flag(_)) if self.lists.is_given(&key(need.clone())) => {
                    key(Need::in_text(&s.info).unwrap_or(need))
                }
                Some(need) => key(need),
                None => Key::Session(id()),
            });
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
        let Some(s) = s.filter(|s| data::asks_something(self.page_read(), s)) else {
            return false;
        };
        // What is on the page stays there while its machine is away: it can be answered once that is back.
        let row = || {
            let rows = self.lists.page.iter().flat_map(|p| &p.rows);
            rows.clone().any(|r| r.key == *key)
        };
        if s.offline_since.is_some() && !row() {
            return false;
        }
        match key {
            Key::Asked(_) | Key::Change(_) => false,
            Key::Prompt(_, id) => self.ask_waits(s, id),
            Key::Dialog(_, id) => {
                let given = self.lists.is_given(key) || self.held(key).is_some();
                let just = self.just_answered(s).and_then(|j| j.as_ref());
                let same = just.is_some_and(|first| asks_first(s, first));
                !given && !same && Self::dialog_of(s) == Some(id)
            }
            Key::Need(..) => {
                let given = self.lists.is_given(key) || self.held(key).is_some();
                !given && self.asked_of(s).contains(key)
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
            k => self.still_listed(k),
        };
        let given = self.lists.given.iter().filter(|(k, _)| listed(k));
        let given = given.map(|(k, until)| (k.clone(), *until)).collect();
        let open = self.lists.page.as_ref().and_then(|p| p.open_question());
        let open = open.cloned();
        let failed = |k: &Key| {
            let p = self.lists.page.as_ref();
            matches!(p.and_then(|p| p.reading.get(k)), Some(Reading::Failed(..)))
        };
        let known = open.and_then(|k| {
            let s = data::session(self, k.session()?)?;
            match &k {
                // A plan whose end isn't listed is read first: its yes isn't to come up under a number that
                // was for something else.
                Key::Need(_, need) if need::is_cut(s, need) && self.reads(s) && !failed(&k) => {
                    return None
                }
                Key::Need(_, need) => return Some((k.clone(), need::listed(s, need)?)),
                Key::Session(_) => return Some((k.clone(), self.only_there(s)?)),
                _ => {}
            }
            let q = s.info.question.clone();
            let q = q.filter(|q| !q.questions.is_empty())?;
            match &k {
                Key::Dialog(s, id) if *id == q.tool_use_id => {
                    Some((k.clone(), Asks::new(s, q.questions, true)))
                }
                _ => None,
            }
        });
        let now = known
            .as_ref()
            .map(|(k, _)| (self.takes_now(k), self.shut_now(k)));
        let words = self.lists.page.as_ref().map(|p| &p.words);
        let asks = words.into_iter().flat_map(|w| w.asks.keys());
        let here = |k: &Key| (k.clone(), self.takes_now(k), self.shut_now(k));
        let here: Vec<_> = asks.map(here).collect();
        self.lists.given = given;
        let Some(p) = &mut self.lists.page else {
            return;
        };
        for (key, here, shut) in here {
            let wrote = p.words.own.get(&key).is_some_and(|i| !i.is_empty());
            let on = matches!(&p.at, Spot::Choice(k, _) if *k == key);
            if let Some(a) = p.words.asks.get_mut(&key) {
                let only_there = a.said.is_some() && a.only_there.is_some();
                a.kept = (shut.is_some() || only_there) && (on || wrote || a.begun_any());
                (a.here, a.shut) = (here, shut);
            }
        }
        if let Some((Key::Session(_), asks)) = &known {
            // It says at any time why it can't be answered now.
            if let Some(a) = known.as_ref().and_then(|(k, _)| p.words.asks.get_mut(k)) {
                (a.detail, a.only_there) = (asks.detail.clone(), asks.only_there.clone());
            }
        }
        if let Some((key, mut asks)) = known.filter(|(k, _)| !p.words.asks.contains_key(k)) {
            if let Some((here, shut)) = now {
                (asks.here, asks.shut) = (here, shut);
            }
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
        let s = key.session().and_then(|id| data::session(self, id));
        match key {
            Key::Dialog(_, id) => self.dialog_listed(id),
            Key::Need(_, need) => s.is_some_and(|s| need.stands(&s.info)),
            Key::Session(_) => s.is_some(),
            Key::Asked(_) | Key::Change(_) | Key::Prompt(..) => false,
        }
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
        let Some(p) = &mut self.lists.page else {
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
        let reply = match key {
            Key::Dialog(session, id) => Some(asks.reply(session, id)),
            _ => key
                .session()
                .and_then(|id| data::session(self, id))
                .and_then(|s| asks.reply_to(need::guards(&self.snap, s))),
        };
        let Some(reply) = reply else {
            // What it is for isn't known well enough.
            let p = self.lists.page.as_mut().expect("it is open");
            p.reading.remove(key);
            if let Some(own) = asks.written(false).into_iter().next() {
                p.words.own.insert(key.clone(), written(&own));
            }
            return p.note("not sent: its session is read again", now);
        };
        self.lists.held.retain(|h| h.key != *key);
        self.lists.held.push(Held {
            list,
            key: key.clone(),
            picked: None,
            words: None,
            draft: None,
            shown: serde_json::Value::Null,
            reply: Some(reply),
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
        // An answer that surely went nowhere leaves the question to whatever its session waits for now.
        let why = match (&h.key, &came) {
            (Key::Need(_, need), Came::Over(_)) if s.tried.is_none() => Some(match need {
                Need::Text(_) => {
                    "Your answer was not sent: its session wrote something else meanwhile. Read it again."
                        .to_owned()
                }
                _ => "Your answer was not sent: its session was at something else just then. Send it again."
                    .to_owned(),
            }),
            (Key::Need(..), Came::Refused(why)) => {
                Some(format!("Your answer was not taken: {}.", why.trim_end_matches('.')))
            }
            _ => None,
        };
        if let Some(why) = why.filter(|_| self.still_listed(&h.key)) {
            return self.asks_again(h, &s.list, why, now);
        }
        if !matches!(came, Came::Refused(_)) {
            self.lists.answered(&h.key, h.asks.as_ref(), now);
        }
        let open = self.lists.page.as_ref().is_some_and(|p| p.list == s.list);
        let told = match came {
            Came::Taken => {
                self.lists.give(h.key.clone(), h.reply.as_ref(), now);
                // What it had written when it raised its flag is no new question.
                if let Key::Need(id, Need::Flag(_)) = &h.key {
                    let text = data::session(self, id).and_then(|s| Need::in_text(&s.info));
                    if let Some(text) = text {
                        let key = Key::Need(id.clone(), text);
                        self.lists.given.insert(key, Some(now + TAKES_IT));
                    }
                }
                (true, text)
            }
            Came::Over(why) => {
                self.lists.unused(h.key.clone(), now);
                // Their own words are theirs. In the browser they are still on its page. Those that may be
                // there stay in the row: in the field they would be one `enter` from going twice.
                let own = h.asks.as_ref().filter(|_| h.web.is_none());
                let own = own.map_or(Vec::new(), |a| a.written(false));
                let maybe = s.tried.is_some() && matches!(h.key, Key::Need(..));
                if !own.is_empty() && !maybe {
                    let words = self.words_of(&s.list);
                    put_back(&mut words.field, &own.join("\n"));
                    words.failed = Some(format!(
                        "Your answer was not used: {why}. What you wrote is in the field."
                    ));
                    if let Some(p) = self.lists.page.as_mut().filter(|_| open) {
                        p.moved = Some(now);
                    }
                }
                if !open {
                    let text = format!("Your answer was not used: {why}.");
                    self.set_status(text, true, now);
                }
                // Of one that may be there nobody can say that.
                let how = match s.tried {
                    Some(_) if maybe && !own.is_empty() => {
                        format!("{why}. You wrote: {}", own.join(" "))
                    }
                    Some(_) if maybe => why,
                    _ => format!("{why}: yours was not used"),
                };
                (false, how)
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
                    a.steps = vec![Step::default(); a.questions.len()];
                    // The same again would be refused again.
                    (a.step, a.only_there) = (0, Some(Shut::Alone));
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

    // What no dialog asks.

    /// What `s` waits for that only its session can be told, and why that is.
    fn only_there(&self, s: &FleetSession) -> Option<Asks> {
        let (i, why) = (&s.info, need::prompt_shut(&self.snap, s));
        let wants = need::wants(i).and_then(|(_, what)| what);
        let asks = |detail: Option<String>| {
            let detail = need::visible(&detail.unwrap_or_default());
            Some(Asks::there(&i.session_id, detail, why))
        };
        match needs_input(i) {
            true => asks(wants),
            // Questions on its own board, or nothing that is known here.
            false => None,
        }
    }

    /// Whether `s` waits with something of its own, and not only with its board.
    pub(super) fn asks_itself(&self, s: &FleetSession) -> bool {
        needs_input(&s.info)
    }

    /// Whether the machine of `s` says what a session wrote.
    pub(super) fn peeks(&self, s: &FleetSession) -> Result<(), Shut> {
        let mut its = self.snap.machines.iter().filter(|m| m.name == s.machine);
        let can = its.any(|m| m.capabilities.iter().any(|c| c == capability::PEEK));
        can.then_some(())
            .ok_or_else(|| Shut::Old(Some(s.machine.clone())))
    }

    /// Whether what `s` wrote can be read right now.
    fn reads(&self, s: &FleetSession) -> bool {
        s.offline_since.is_none() && s.info.moving.is_none() && self.peeks(s).is_ok()
    }

    /// Whether the session of `key` takes an answer from here right now.
    fn takes_now(&self, key: &Key) -> bool {
        match key {
            Key::Need(id, _) => {
                let s = data::session(self, id);
                s.is_some_and(|s| s.offline_since.is_none() && s.info.moving.is_none())
            }
            _ => self.dialog_here(key),
        }
    }

    /// Why what `key` is can't be answered from here, as the fleet is now.
    pub(super) fn shut_now(&self, key: &Key) -> Option<Shut> {
        match key {
            Key::Need(id, _) => need::shut(&self.snap, data::session(self, id)?),
            Key::Dialog(id, _) if !self.dialog_here(key) => {
                let s = data::session(self, id)?;
                Some(need::dialog_shut(&self.snap, s))
            }
            Key::Session(id) => {
                let s = data::session(self, id).filter(|s| s.offline_since.is_some());
                s.map(|s| Shut::Offline(s.machine.clone()))
            }
            _ => None,
        }
    }

    /// An answer is there, and its session doesn't show yet that it read it.
    pub(super) fn unread_there(&self, key: &Key) -> bool {
        matches!(key, Key::Need(_, Need::Text(_))) && self.still_listed(key)
    }

    /// What of a session to read now, to show what it wrote with what it waits for: the open one, once.
    pub(in crate::fleet::view) fn need_wanted(&mut self, now: Instant) -> Option<Key> {
        let key = self.lists.page.as_ref()?.open_question()?.clone();
        let its = match &key {
            Key::Need(_, Need::Text(_) | Need::Flag(_)) => true,
            // Most plans are whole as they are listed.
            Key::Need(id, need) => data::session(self, id).is_some_and(|s| need::is_cut(s, need)),
            Key::Dialog(..) => !self.dialog_here(&key),
            Key::Session(_) => true,
            _ => false,
        };
        let s = data::session(self, key.session()?).filter(|_| its)?;
        if !self.reads(s) {
            return None;
        }
        let p = self.lists.page.as_mut()?;
        let waits = match p.reading.get(&key) {
            None => false,
            Some(Reading::Asked) => true,
            Some(Reading::Failed(_, at)) => within(Some(*at), now, AGAIN),
        };
        if waits
            || p.asks(&key)
                .is_some_and(|a| a.belongs.is_some() && !a.stale)
        {
            return None;
        }
        p.reading.insert(key.clone(), Reading::Asked);
        Some(key)
    }

    /// What the session of `key` wrote, or why that couldn't be read.
    pub(in crate::fleet::view) fn need_read(
        &mut self,
        key: &Key,
        got: Result<Peek, String>,
        now: Instant,
    ) {
        let (here, shut) = (self.takes_now(key), self.shut_now(key));
        let (id, need) = match key {
            Key::Need(id, need) => (id, Some(need)),
            Key::Session(id) => (id, None),
            Key::Dialog(session, id) => {
                self.dialog_read(session, id, got, now);
                return self.dialogs_sync();
            }
            _ => return,
        };
        let asks = got.map(|peek| {
            let s = data::session(self, id)?;
            match need {
                Some(need) => need::asks(&self.snap, s, need, Some(&peek)),
                None => Some(self.only_there(s)?.with_belongs(need::beside(&peek))),
            }
        });
        let Some(p) = &mut self.lists.page else {
            return;
        };
        let mut asks = match asks {
            Ok(Some(asks)) => asks,
            // It isn't listed just now, or is gone.
            Ok(None) => {
                let why = "its session isn't there right now".to_owned();
                p.reading.insert(key.clone(), Reading::Failed(why, now));
                return;
            }
            Err(why) => {
                p.reading.insert(key.clone(), Reading::Failed(why, now));
                // Of a plan its start is there.
                return self.dialogs_sync();
            }
        };
        p.reading.remove(key);
        if let Some(had) = p.words.asks.get_mut(key).filter(|a| a.stale) {
            // Read again, it is what it was: nothing moves, and what was begun stays.
            if had.said == asks.said && had.questions == asks.questions && had.cut == asks.cut {
                (had.belongs, had.stale) = (asks.belongs, false);
                return;
            }
        }
        if let Some(had) = p.words.asks.get(key) {
            // What they wrote there is theirs, whatever it asks now.
            let own = had.written(false).into_iter().next();
            if let Some(own) = own.filter(|_| !p.words.own.contains_key(key)) {
                p.words.own.insert(key.clone(), written(&own));
            }
        }
        // A number that was for the choices before is for none of these, and who was writing goes on with that.
        let was = p.options(key);
        (asks.here, asks.shut) = (here, shut);
        if let Some(asks) = asks.said.as_ref().and_then(Said::asks) {
            p.titles.insert(key.clone(), need::label(asks));
        }
        let own =
            matches!(&p.at, Spot::Choice(k, n) if k == key && was.is_some_and(|w| *n == w + 1));
        // Who was writing goes on there, and not in the field, also where nothing takes it any more.
        let wrote = p.words.own.get(key).is_some_and(|i| !i.is_empty());
        asks.kept = asks.only_there.is_some() && (own || wrote);
        let had = p.words.asks.insert(key.clone(), asks);
        if let (Some(_), Spot::Choice(k, _)) = (&had, &p.at) {
            if k == key {
                p.at = match p.options(key).filter(|_| own) {
                    Some(now) => Spot::Choice(key.clone(), now + 1),
                    None => Spot::Question(key.clone()),
                };
                p.digit = None;
            }
        }
        if p.open_question() == Some(key) {
            let first = had.is_none() && p.at == Spot::Question(key.clone()) && p.find.is_none();
            p.came_up = Some(now);
            if first {
                self.open_question(key.clone(), now);
                // That was read just now.
                let p = self.lists.page.as_mut().expect("it is open");
                p.words
                    .asks
                    .entry(key.clone())
                    .and_modify(|a| a.stale = false);
            }
        }
        self.page_sync();
    }

    /// The answer `h` went nowhere, as `text` says, and its session still waits: what it wrote is read again,
    /// and what they wrote is still there.
    fn asks_again(&mut self, h: Held, list: &str, mut text: String, now: Instant) {
        let (key, asks) = (h.key, h.asks);
        let words = self.words_of(list);
        let own = asks.and_then(|a| a.written(false).into_iter().next());
        if let Some(own) = own {
            put_back(words.own.entry(key.clone()).or_default(), &own);
            text += " What you wrote is still there.";
        }
        words.asks.remove(&key);
        words.failed = Some(text.clone());
        let open = self.lists.page.as_mut().filter(|p| p.list == list);
        match open {
            Some(p) => {
                p.reading.remove(&key);
                p.titles.remove(&key);
            }
            None => self.set_status(text, true, now),
        }
        self.page_sync();
    }

    /// Questions in text that go by other words in the fleet's list by now: it has only a few of them, and
    /// says them anew at times. What was begun goes on, and what its session wrote is read again before
    /// anything is answered there.
    pub(super) fn needs_renamed(&mut self) {
        let Some(p) = &self.lists.page else {
            return;
        };
        let held = self.lists.held.iter().map(|h| &h.key);
        let all: HashSet<&Key> = (p.rows.iter().map(|r| &r.key))
            .chain(p.words.own.keys())
            .chain(self.lists.given.keys())
            .chain(held)
            .collect();
        let now = |k: &Key| {
            let Key::Need(id, need @ Need::Text(_)) = k else {
                return None;
            };
            let s = data::session(self, id)?;
            let flag = Need::of(&s.info).filter(|n| matches!(n, Need::Flag(_)));
            let flag = flag.map(|n| Key::Need(id.clone(), n));
            if flag.is_some_and(|k| !self.lists.is_given(&k)) {
                return None;
            }
            let to = Need::in_text(&s.info).filter(|to| to != need)?;
            let to = Key::Need(id.clone(), to);
            // One that is over, as its row says, stays that.
            let over = p.told.contains_key(k) && !self.lists.is_given(k);
            let known = p.rows.iter().any(|r| r.key == to)
                || self.held(&to).is_some()
                || self.lists.given.contains_key(&to);
            (!over && !known).then(|| (k.clone(), to))
        };
        let all: Vec<(Key, Key)> = all.into_iter().filter_map(now).collect();
        for (was, to) in all {
            // An answer on its way, or just given, is still the answer to that: it isn't asked for twice.
            for h in self.lists.held.iter_mut().filter(|h| h.key == was) {
                h.key = to.clone();
            }
            for k in self.lists.web.values_mut().filter(|k| **k == was) {
                *k = to.clone();
            }
            if let Some(until) = self.lists.given.remove(&was) {
                self.lists.given.insert(to.clone(), until);
            }
            let p = self.lists.page.as_mut().expect("it is open");
            p.goes_by(&was, &to);
            if let Some(told) = p.told.remove(&was) {
                p.told.insert(to.clone(), told);
            }
            p.reading.remove(&was);
            p.titles.remove(&was);
            if let Some(a) = p.words.asks.get_mut(&to) {
                a.was_opened();
            }
        }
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
