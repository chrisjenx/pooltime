//! The page of an assistant's list (#660): what waits for the owner's answer, what they asked for and
//! how far it is, over the whole window, with a field to tell or ask the assistant something. It opens
//! in the place of the assistant's own session, which is the chat behind Tab.
//!
//! Nothing on it opens, closes or moves by itself. `rows` makes its lines from the list
//! ([`crate::fleet::list`]) and the fleet's sessions, `keys` is what the owner does, `draw` puts it on
//! the screen. The list is the fleet server's; the page says only what that has, or what is on its way
//! there.

mod data;
mod draw;
mod keys;
mod pictures;
mod rows;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use super::app::{within, Action, App};
use super::input::Input;
use super::model::RowId;
use crate::fleet::proto::{server_capability, FleetSession};
use crate::fleet::retry;

pub use data::{heads, Head, Read};
pub(super) use draw::{layout, paint, Layout};
pub(super) use pictures::open as open_pictures;

/// How often the lists are asked for while one is open, and while none is.
const EVERY: Duration = Duration::from_millis(1500);
const SELDOM: Duration = Duration::from_secs(30);
/// How long an answer to a question takes at the most before another may be asked for.
const GIVE_UP: Duration = Duration::from_secs(40);
/// How long an answer is held, in which it can be changed; and one that can't be undone.
const HOLD: Duration = Duration::from_secs(5);
const HOLD_FOR_GOOD: Duration = Duration::from_secs(10);
/// How long until one that couldn't be handed over is tried again.
const AGAIN: Duration = Duration::from_secs(5);
/// An `enter` this soon after a question came up was meant for what was there before.
const TOO_SOON: Duration = Duration::from_millis(1500);
/// How long the bottom line says something of its own.
const SAID_FOR: Duration = Duration::from_secs(4);

/// What the page asks of the fleet server, or of this computer.
#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Say {
        list: String,
        text: String,
        send_id: String,
        about: Option<u64>,
    },
    Drop {
        list: String,
        request: u64,
    },
    Pictures(pictures::Show),
    Copy(String),
}

/// A question on the page: one on the list, or what a session waits for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Asked(u64),
    Session(String),
}

/// What is one line until it is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fold {
    /// The questions beside the open one, in a small window.
    Others,
    WentOut,
    Waits,
    NotStarted,
    Done,
    Found,
    Sessions,
}

/// Something the cursor can stand on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Spot {
    /// Nothing on the page can be chosen.
    Nowhere,
    Question(Key),
    Pictures(Key),
    /// All of a long question.
    All(Key),
    Copy(Key),
    /// A choice, from 1. The one after the last is the owner's own words.
    Choice(Key, usize),
    Message(u64),
    Fold(Fold),
    Request(u64),
    /// Tell the assistant something about a request.
    Tell(u64),
    On(u64, String),
    Link(u64, usize),
    Drop(u64),
    DropYes(u64),
    DropNo(u64),
    Session(String),
}

/// The one thing that is open.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Open {
    Question(Key),
    Request(u64),
}

/// An answer that the assistant doesn't have yet.
#[derive(Debug)]
struct Held {
    list: String,
    question: u64,
    picked: Option<usize>,
    words: Option<String>,
    /// What the owner had before them.
    shown: serde_json::Value,
    for_good: bool,
    due: Instant,
    state: HeldState,
}

#[derive(Debug, PartialEq)]
enum HeldState {
    Holding,
    Sending,
    /// It couldn't be handed over, and is tried again.
    Waiting,
    /// The server has it: in the list of this `rev`.
    Sent(u64),
}

/// An answer on its way.
#[derive(Clone, Debug, PartialEq)]
pub struct Send {
    pub list: String,
    pub question: u64,
    pub picked: Option<usize>,
    pub words: Option<String>,
    pub shown: serde_json::Value,
    /// How long it is to be held still.
    pub wait: Duration,
}

/// Words for the assistant that aren't on the list yet.
#[derive(Debug)]
struct Said {
    send_id: String,
    text: String,
    about: Option<u64>,
    /// The server has it: in the list of this `rev`.
    kept: Option<u64>,
}

/// What is asked of the server.
#[derive(Debug, PartialEq)]
pub enum Want {
    Heads,
    List(String),
}

/// That the owner left a list's page, and what they had seen.
#[derive(Clone, Debug, PartialEq)]
pub struct Left {
    pub list: String,
    pub at: u64,
    pub seen: Vec<u64>,
}

/// The assistants' lists, and the page of one.
#[derive(Default)]
pub struct Lists {
    heads: Vec<Head>,
    /// When something was last asked for, and whether the answer is still to come.
    asked: Option<Instant>,
    flying: bool,
    held: Vec<Held>,
    page: Option<Page>,
    left: Option<Left>,
}

/// A page that is open.
struct Page {
    list: String,
    read: Option<Read>,
    /// Why the list could not be read, last.
    trouble: Option<String>,
    /// When it was opened, and when the owner had left it before, by the server's clock.
    opened: u64,
    since: u64,
    at: Spot,
    open: Option<Open>,
    unfolded: HashSet<Fold>,
    /// Nothing waited for the owner when it was opened.
    quiet: bool,
    /// Answers that are shown whole.
    whole: HashSet<u64>,
    /// Questions that are.
    all: HashSet<Key>,
    field: Input,
    own: HashMap<Key, Input>,
    tell: HashMap<u64, Input>,
    find: Option<Input>,
    /// The question whose own words came out of the field, by Tab.
    lifted: Option<Key>,
    /// A number that chose something, and where the cursor was: typing on makes it text.
    digit: Option<(char, Spot)>,
    came_up: Option<Instant>,
    /// The questions on the page in their order: one that is over stays until the page is left.
    rows: Vec<Row>,
    /// What was copied last, and when.
    copied: Option<(Key, u64)>,
    said: Vec<Said>,
    /// Words that didn't arrive, under the id they had: they may be there after all.
    retry: Option<(String, Option<u64>, String)>,
    failed: Option<String>,
    note: Option<(String, Instant)>,
    esc: Option<Instant>,
    dropping: Option<u64>,
    /// The requests on it, with their stage, when the cursor came among them: none changes its place
    /// meanwhile.
    pinned: RefCell<Option<Vec<(u64, data::Place)>>>,
    view: View,
}

/// A question that has, or had, a row.
#[derive(Clone, Debug)]
struct Row {
    key: Key,
    title: String,
    /// The session's name, or none for the assistant's own.
    who: String,
    at: Option<u64>,
}

/// Where the page was scrolled to when it was last drawn.
#[derive(Default)]
struct View {
    top: Cell<usize>,
    /// The cursor's place then, and how far below the top of the window its row was.
    anchor: RefCell<Option<(Spot, isize)>>,
    /// The wheel moved the page away from the cursor.
    loose: Cell<bool>,
    size: Cell<(u16, u16)>,
    /// The spots in their order, each with its part of the page.
    spots: RefCell<Vec<(Spot, rows::Part)>>,
    /// The sorted messages that were in view.
    seen: RefCell<BTreeSet<u64>>,
}

impl Page {
    fn new(list: String) -> Page {
        Page {
            list,
            read: None,
            trouble: None,
            opened: 0,
            since: 0,
            at: Spot::Nowhere,
            open: None,
            unfolded: HashSet::new(),
            quiet: false,
            whole: HashSet::new(),
            all: HashSet::new(),
            field: Input::default(),
            own: HashMap::new(),
            tell: HashMap::new(),
            find: None,
            lifted: None,
            digit: None,
            came_up: None,
            rows: Vec::new(),
            copied: None,
            said: Vec::new(),
            retry: None,
            failed: None,
            note: None,
            esc: None,
            dropping: None,
            pinned: RefCell::default(),
            view: View::default(),
        }
    }

    fn open_question(&self) -> Option<&Key> {
        match &self.open {
            Some(Open::Question(k)) => Some(k),
            _ => None,
        }
    }

    fn note(&mut self, text: impl Into<String>, now: Instant) {
        self.note = Some((text.into(), now));
    }
}

impl App {
    /// Whether the page of a list is what the view shows.
    pub fn on_page(&self) -> bool {
        self.lists.page.is_some()
    }

    /// Nothing of the page's is open or on its way.
    pub(super) fn page_settled(&self) -> bool {
        self.lists.page.is_none() && self.lists.held.is_empty() && self.lists.left.is_none()
    }

    /// The list whose assistant `s` is.
    fn list_of(&self, s: &FleetSession) -> Option<&Head> {
        self.lists.heads.iter().find(|h| {
            let its = h.assistant.as_deref().is_some_and(|a| s.info.is(a));
            its && s.info.profile.as_deref() == Some(h.profile.as_str())
        })
    }

    /// Open the page of `s`'s list, if it is an assistant with one. Whether it did.
    pub(super) fn open_page(&mut self, s: &FleetSession) -> bool {
        let Some(id) = self.list_of(s).map(|h| h.id.clone()) else {
            return false;
        };
        self.lists.page = Some(Page::new(id));
        self.lists.asked = None;
        self.peek = false;
        self.help = false;
        true
    }

    /// Leave the page for the session list, with the cursor on the assistant.
    fn leave_page(&mut self) {
        let Some(page) = self.lists.page.take() else {
            return;
        };
        let seen = page.view.seen.take().into_iter().collect();
        if let Some(read) = &page.read {
            self.lists.left = Some(Left {
                list: page.list,
                at: read.now,
                seen,
            });
            if let Some(a) = &read.whole.about.assistant {
                let row = self.snap.sessions.iter().find(|s| s.info.is(a));
                if let Some(id) = row.map(|s| s.info.session_id.clone()) {
                    self.select(&RowId::Session(id));
                }
            }
        }
    }

    /// That the page was left, once; with `quit` also when it still is open.
    pub(super) fn page_left(&mut self, quit: bool) -> Option<Left> {
        if quit {
            self.leave_page();
        }
        self.lists.left.take()
    }

    /// What to ask the server for now.
    pub(super) fn lists_wanted(&mut self, now: Instant) -> Option<Want> {
        let keeps = |c: &String| c == server_capability::LISTS;
        if !self.snap.server_capabilities.iter().any(keeps) {
            return None;
        }
        if self.lists.flying && within(self.lists.asked, now, GIVE_UP) {
            return None;
        }
        let l = &mut self.lists;
        let every = if l.page.is_some() { EVERY } else { SELDOM };
        let want = match &l.page {
            Some(p) => {
                let known = l.heads.iter().find(|h| h.id == p.list);
                let new = match &p.read {
                    None => p.trouble.is_none(),
                    Some(r) => known.is_some_and(|h| h.rev > r.rev),
                };
                new.then(|| Want::List(p.list.clone()))
            }
            None => None,
        };
        let want = match want {
            Some(w) => w,
            None if within(l.asked, now, every) => return None,
            None => Want::Heads,
        };
        (l.asked, l.flying) = (Some(now), true);
        Some(want)
    }

    /// Ask again at once: something was sent.
    fn lists_changed(&mut self) {
        self.lists.asked = None;
    }

    pub(super) fn lists_came(&mut self, got: Result<Vec<Head>, String>) {
        self.lists.flying = false;
        match got {
            Ok(heads) => {
                self.lists.heads = heads;
                if let Some(p) = &mut self.lists.page {
                    let there = self.lists.heads.iter().any(|h| h.id == p.list);
                    p.trouble = (!there).then(|| "This list is not there any more.".into());
                }
            }
            Err(why) => {
                if let Some(p) = &mut self.lists.page {
                    p.trouble = Some(why);
                }
            }
        }
    }

    pub(super) fn list_came(&mut self, id: &str, got: Result<Read, String>, now: Instant) {
        self.lists.flying = false;
        let Some(p) = self.lists.page.as_mut().filter(|p| p.list == id) else {
            return;
        };
        match got {
            Err(why) => {
                p.trouble = Some(why);
                // One that can't be read is not asked for again and again.
                if let (Some(r), Some(h)) =
                    (&mut p.read, self.lists.heads.iter().find(|h| h.id == id))
                {
                    r.rev = r.rev.max(h.rev);
                }
            }
            Ok(read) => {
                let first = p.read.is_none();
                if first {
                    p.opened = read.now;
                    p.since = read.whole.about.left_at.unwrap_or(read.made_at);
                }
                p.trouble = None;
                let there = |s: &Said| s.kept.is_some_and(|rev| rev <= read.rev);
                p.said.retain(|s| !there(s));
                let has = |h: &Held| matches!(h.state, HeldState::Sent(rev) if rev <= read.rev);
                self.lists.held.retain(|h| h.list != id || !has(h));
                p.read = Some(read);
                self.page_sync();
                if first {
                    self.page_begin(now);
                }
            }
        }
    }

    /// The fleet or the list changed: questions that are new get a row, below the others.
    pub(super) fn page_sync(&mut self) {
        let Some(p) = &self.lists.page else {
            return;
        };
        let Some(read) = &p.read else {
            return;
        };
        let now = data::questions(self, read);
        let p = self.lists.page.as_mut().expect("it is open");
        for q in now {
            match p.rows.iter_mut().find(|r| r.key == q.key) {
                Some(r) => *r = q,
                None => p.rows.push(q),
            }
        }
        // One that was answered elsewhere, or that nobody needs any more, says so in its row.
        let Some(key) = p.open_question().cloned() else {
            return;
        };
        let answerable = match &key {
            Key::Asked(n) => self.can_change(*n),
            Key::Session(_) => false,
        };
        if !answerable && !self.waits(&key) {
            let p = self.lists.page.as_mut().expect("it is open");
            (p.open, p.digit, p.lifted) = (None, None, None);
            p.at = Spot::Question(key);
        }
    }

    /// The first thing that can be done stands open, or under the cursor.
    fn page_begin(&mut self, now: Instant) {
        if !self.open_next(None, now) {
            // Nothing waits: there is room for what else is of interest, as long as the page is open.
            let p = self.lists.page.as_mut().expect("it is open");
            p.quiet = p.rows.is_empty();
            if p.quiet {
                p.unfolded.insert(Fold::NotStarted);
            }
        }
    }

    /// Open the next question that waits, after the row of `after`, else the first. Whether there is one.
    fn open_next(&mut self, after: Option<&Key>, now: Instant) -> bool {
        let Some(p) = &self.lists.page else {
            return false;
        };
        let at = after.and_then(|k| p.rows.iter().position(|r| r.key == *k));
        let from = at.map_or(0, |i| i + 1);
        let order = p.rows[from..].iter().chain(&p.rows[..from]);
        let mut waits = order.filter(|r| self.waits(&r.key));
        let next = waits.next().map(|r| r.key.clone());
        let Some(key) = next else {
            return false;
        };
        self.open_question(key, now);
        true
    }

    fn open_question(&mut self, key: Key, now: Instant) {
        let first = self.first_of(&key);
        let Some(p) = &mut self.lists.page else {
            return;
        };
        p.at = first;
        p.open = Some(Open::Question(key));
        p.came_up = Some(now);
        p.digit = None;
        p.dropping = None;
        p.view.loose.set(false);
        // A question that is too long for the window begins at the way to all of it.
        let (width, height) = p.view.size.get();
        let area = ratatui::layout::Rect::new(0, 0, width, height);
        let long = layout(self, area, now, crate::util::now_ms()).is_some_and(|l| {
            let all = |s: &Option<Spot>| matches!(s, Some(Spot::All(_)));
            l.spots.iter().any(all)
        });
        let p = self.lists.page.as_mut().expect("it is open");
        if let (true, Spot::Question(k)) = (long && height > 0, &p.at) {
            p.at = Spot::All(k.clone());
        }
    }

    /// Where the cursor stands in question `key` when it opens: on something that answers nothing.
    fn first_of(&self, key: &Key) -> Spot {
        let q = match key {
            Key::Asked(n) => self.question(*n),
            Key::Session(_) => None,
        };
        match q {
            Some(q) if !q.pictures.is_empty() => Spot::Pictures(key.clone()),
            Some(q) if q.run.is_some() => Spot::Copy(key.clone()),
            _ => Spot::Question(key.clone()),
        }
    }

    fn page_read(&self) -> Option<&Read> {
        self.lists.page.as_ref()?.read.as_ref()
    }

    fn question(&self, n: u64) -> Option<&crate::fleet::list::Question> {
        self.page_read()?.whole.questions.get(&n)
    }

    fn held(&self, n: u64) -> Option<&Held> {
        let list = &self.lists.page.as_ref()?.list;
        let mut its = self.lists.held.iter();
        its.find(|h| h.question == n && h.list == *list)
    }

    /// Whether question `key` waits for the owner.
    fn waits(&self, key: &Key) -> bool {
        match key {
            Key::Asked(n) => self.question(*n).is_some_and(|q| q.open()) && self.held(*n).is_none(),
            Key::Session(id) => data::session(self, id).is_some_and(data::asks),
        }
    }

    /// Keep the answer to question `n` for a moment, then send it; the next question opens, but after
    /// what can't be undone.
    fn answer(&mut self, n: u64, picked: Option<usize>, words: Option<String>, now: Instant) {
        let Some(q) = self.question(n) else {
            return;
        };
        let (shown, for_good) = (q.asks(), q.for_good);
        let p = self.lists.page.as_mut().expect("it is open");
        self.lists
            .held
            .retain(|h| h.question != n || h.list != p.list);
        self.lists.held.push(Held {
            list: p.list.clone(),
            question: n,
            picked,
            words,
            shown,
            for_good,
            due: now + if for_good { HOLD_FOR_GOOD } else { HOLD },
            state: HeldState::Holding,
        });
        let key = Key::Asked(n);
        p.open = None;
        p.lifted = None;
        p.at = Spot::Question(key.clone());
        if !for_good {
            self.open_next(Some(&key), now);
        }
    }

    /// The answers that are to go now. With `all` the rest too, each still held for its time: nobody
    /// looks at the page meanwhile. With `at_once`, not even that: the view ends.
    pub(super) fn answers_due(&mut self, now: Instant, all: bool, at_once: bool) -> Vec<Send> {
        let mut out = Vec::new();
        for h in &mut self.lists.held {
            let ready = matches!(h.state, HeldState::Holding | HeldState::Waiting);
            if !ready || !(all || h.due <= now) {
                continue;
            }
            h.state = HeldState::Sending;
            let wait = match at_once {
                true => Duration::ZERO,
                false => h.due.saturating_duration_since(now),
            };
            out.push(Send {
                list: h.list.clone(),
                question: h.question,
                picked: h.picked,
                words: h.words.clone(),
                shown: h.shown.clone(),
                wait,
            });
        }
        out
    }

    /// What came of an answer: the list's `rev` with it.
    pub(super) fn answer_sent(&mut self, s: &Send, got: anyhow::Result<u64>, now: Instant) {
        self.lists_changed();
        let its = |h: &Held| h.list == s.list && h.question == s.question;
        let Some(i) = self.lists.held.iter().position(its) else {
            return;
        };
        let why = match got {
            Ok(rev) => {
                self.lists.held[i].state = HeldState::Sent(rev);
                // Nobody waits for the list to say so where its page isn't open.
                if self.lists.page.as_ref().is_none_or(|p| p.list != s.list) {
                    self.lists.held.remove(i);
                }
                return;
            }
            Err(e) => match retry::refused(&e) {
                Some(r) if r.status.is_client_error() && r.status.as_u16() != 429 => {
                    r.message.clone()
                }
                _ => {
                    let h = &mut self.lists.held[i];
                    (h.state, h.due) = (HeldState::Waiting, now + AGAIN);
                    return;
                }
            },
        };
        // It is open again, and what the owner wrote is still there.
        let h = self.lists.held.remove(i);
        let text = format!("Your answer was not taken: {why}.");
        match self.lists.page.as_mut().filter(|p| p.list == s.list) {
            Some(p) => {
                if let Some(w) = h.words {
                    p.own.entry(Key::Asked(h.question)).or_default().set(&w);
                }
                p.failed = Some(text);
            }
            None => self.set_status(text, true, now),
        }
    }

    /// The answers that the server did not confirm, for the end of the view.
    pub(super) fn answers_unsent(&self) -> Vec<String> {
        let gone = |h: &&Held| !matches!(h.state, HeldState::Sent(_));
        let n = self.lists.held.iter().filter(gone).count();
        let line = match n {
            0 => return Vec::new(),
            1 => "An answer on your assistant's list may not have arrived: look at it again.",
            _ => "Some answers on your assistant's list may not have arrived: look at them again.",
        };
        vec![line.to_owned()]
    }

    /// What came of words for the assistant.
    pub(super) fn said_sent(&mut self, list: &str, send_id: &str, got: anyhow::Result<u64>) {
        self.lists_changed();
        let Some(p) = self.lists.page.as_mut().filter(|p| p.list == list) else {
            return;
        };
        let Some(i) = p.said.iter().position(|s| s.send_id == send_id) else {
            return;
        };
        let why = match got {
            Ok(rev) => {
                p.said[i].kept = Some(rev);
                return;
            }
            Err(e) => match retry::refused(&e) {
                Some(r) => r.message.clone(),
                None => "the fleet server doesn't answer".into(),
            },
        };
        let s = p.said.remove(i);
        // Back to where it was typed, before anything typed there since.
        let input = match s.about {
            Some(r) => p.tell.entry(r).or_default(),
            None => &mut p.field,
        };
        match input.is_empty() {
            true => {
                input.set(&s.text);
                p.retry = Some((s.text, s.about, s.send_id));
            }
            false => input.put_line(0, &s.text),
        }
        p.failed = Some(format!("Not sent: {why}. Enter tries again."));
    }

    /// What came of something else that was asked for: nothing is said of what went well.
    pub(super) fn page_told(&mut self, why: Option<String>, now: Instant) {
        self.lists_changed();
        match (why, &mut self.lists.page) {
            (Some(why), Some(p)) => p.failed = Some(why),
            (Some(why), None) => self.set_status(why, true, now),
            (None, _) => {}
        }
    }
}

/// The session that is opened from the page, or why it can't be.
fn attach(app: &mut App, id: &str, now: Instant) -> Action {
    let s = data::session(app, id).cloned();
    let why = match s {
        Some(s) if s.offline_since.is_some() => app.offline_words(&s.machine),
        Some(s) if s.info.moving.is_some() => format!("{} is moving: try again", s.info.name),
        Some(s) => return Action::Attach(s),
        None => "that session is gone".into(),
    };
    if let Some(p) = &mut app.lists.page {
        p.note(why, now);
    }
    Action::None
}
