//! A project's page: where it stands, then every decision of every session in it, one under
//! the other. The one under the cursor is open and is the item card drawn small: its brief, its
//! picks, its agree key and its risk check are the card's own ([`Card`] with `full` off).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::asks::{cut_cols, Asks, NAME_MIN, NAME_MOST};
use super::block::{act_spans, first_clause, needs_line, without_options, wrap_spans, Fit, Frame};
use super::brief::{Brief, Rec};
use super::first::{asking_words, Stage};
use super::home::{
    clip, decisions, ends, first_sentence, project_name, real_risk, todo_order, wanted, Drawn, Has,
    Key, WIDE,
};
use super::images::hidden_images;
use super::once::{self, once};
use super::parts::{self, Place};
use super::reply::{Given, Reply, CHANGED};
use super::rich::{steps_more, CardLines, Linker};
use super::sends::{sends_in, Answered, Way, Words, HOLD, WITH_ITS};
use super::{
    card_said, card_said_at, checks_short, clock, has_question, is_draft, item_peek, message_lines,
    one_line, option_label, pr_state, reviewable, row_parts, sent_and_open, AItem, Card, Confirm,
    Field, Open, Sel, State, AGREE_AFTER, CARD_RECENT, CARD_WIDTH, DISPLACED_FOR, OWN_MOVE_FOR,
    REPEAT_GAP, SENT_KINDS,
};
use crate::config::Level;
use crate::fleet::asking::asking;
use crate::fleet::proto::{FlagSource, FleetSession, NeedsYou, PrInfo, SessionState};
use crate::fleet::view::app::{Action, App};
use crate::fleet::view::flags::same_flag;
use crate::fleet::view::model::{
    age, fit_what, needs_input, pad, plain, still_working, summary, work_age, work_group, Group,
    STILL_WORKING,
};
use crate::fleet::view::ui::{safe_url, AMBER, DARK_GREY, GREY, LAVENDER, RED};

/// From this width the page keeps its left [`PAGE_WIDTH`] columns and shows what the open
/// decision's session said on the right.
pub(super) const SIDE_FROM: usize = 158;
/// The page's width beside that.
pub(super) const PAGE_WIDTH: usize = 118;
/// Where a decision's own lines start, and its text after their labels.
pub(super) const INDENT: usize = 4;
pub(super) const LABEL: usize = 11;
/// A page this short, or a narrow one, gives up its facts before it scrolls.
const SHORT: usize = 22;
/// From this many lines more of what a session said shows above its dialog.
const TALL: usize = 32;
/// All that a question is about, whatever that takes.
const ALL: usize = usize::MAX;
/// From this many lines a job has room for a row of what was said beside three of its steps.
const ASKED: usize = 15;
/// On fewer rows than this the to-dos are one line while the cursor is on something else.
const ONE_TODO: usize = 14;
/// How much of its project's name a page's heading keeps before the right side gives way.
const NAME_LEAST: usize = 24;

/// A section under the decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    /// What only the owner can do and said they do later.
    Jobs,
    Working,
    /// Every other session that has no line above or under To check.
    Other,
    ToCheck,
    Handled,
    /// The rows of [`Section::Other`] past the first [`OTHER_MOST`]: a line at its end, until it is
    /// opened.
    Older,
}

const SECTIONS: [Section; 5] = [
    Section::Jobs,
    Section::Working,
    Section::Other,
    Section::ToCheck,
    Section::Handled,
];
/// How many rows of the other sessions show at once.
const OTHER_MOST: usize = 8;
/// How many lines what a session said takes under the cursor.
const SAID_MOST: usize = 3;

/// Where a session's row is, and what puts it in its place there: one that asks first, then the
/// one that stopped last.
#[derive(Clone, Copy, Debug)]
struct Stay {
    section: Section,
    place: (bool, u64),
}

/// An open project page.
#[derive(Clone, Debug)]
pub(super) struct Page {
    pub profile: String,
    pub project: String,
    /// The decisions in the order they show: fixed when the page opened, new ones last.
    pub order: Vec<i64>,
    /// The to-dos in the order they show: fixed as the decisions', new ones last.
    todos: Vec<Todo>,
    /// How many to-dos the page has had: what the next one goes by.
    todos_had: u64,
    /// Each decision's item as last listed: its line stays once it is answered.
    items: HashMap<i64, AItem>,
    pub cursor: Option<Sel>,
    /// The decisions that came while the page was open.
    came: HashSet<i64>,
    /// Those `x` took off the list here.
    off: HashSet<i64>,
    /// The same, the latest last: `u` brings them back one by one.
    last_x: Vec<i64>,
    open: BTreeSet<Section>,
    /// The rows of sessions that stay where they are whatever the session does: the one under the
    /// cursor, and those with words of the owner's that are not sent.
    stays: HashMap<String, Stay>,
    /// What was read of each decision's session, for coming back to it.
    read: HashMap<i64, Card>,
    /// `enter` is dropped until then: after the page opened or the cursor moved on by itself, so
    /// a key meant for what was there never acts on what came. A dropped one puts it off a little
    /// ([`REPEAT_GAP`]), so a key that is held down never gets through and one pressed again does.
    /// After the owner's own answer a short pause is enough: where the cursor comes to by itself
    /// nothing is given that an `enter` could send ([`Reply::rests`]).
    quiet: Instant,
    /// The same for `tab`.
    quiet_tab: Instant,
    /// The same for the keys that act at once on what the cursor is on, after it moved on by
    /// itself; moving it ends the wait.
    displaced: Option<Instant>,
    /// Lines of a decision taller than the screen that are scrolled off; `None` until the owner
    /// scrolls: what the keys act on is in sight then.
    scroll: Option<usize>,
}

/// A to-do of a page: a flag one of its sessions has up. Its line stays once it is dismissed.
#[derive(Clone, Debug)]
struct Todo {
    /// What the cursor knows it by.
    n: u64,
    session_id: String,
    name: String,
    flag: NeedsYou,
    /// When its dismissal was sent (Unix ms).
    sent: Option<u64>,
}

/// What a key that answers says on a to-do that is open.
const NO_ANSWER: &str = "nothing to answer here: x dismisses it";

impl Page {
    /// The first line of its open decision that shows, where the owner scrolled it.
    pub(super) fn scrolled(&self) -> Option<usize> {
        self.scroll
    }

    fn todo(&self, n: u64) -> Option<&Todo> {
        self.todos.iter().find(|t| t.n == n)
    }

    /// The session whose row or to-do the cursor is on.
    pub(super) fn session_here(&self) -> Option<&str> {
        match self.cursor.as_ref()? {
            Sel::Session(id) => Some(id),
            Sel::Todo(n) => self.todo(*n).map(|t| t.session_id.as_str()),
            _ => None,
        }
    }

    pub(super) fn item_mut(&mut self, id: i64) -> Option<&mut AItem> {
        self.items.get_mut(&id)
    }
}

/// How a decision of the page stands.
enum Stand<'a> {
    Open,
    Answered(&'a Answered),
    /// Its answer is with the session's machine ([`super::sends::Note`]).
    Queued,
    /// Its answer came back.
    Returned,
    /// `x` took it off the list.
    Off,
    /// The assistant answered it.
    Theirs,
    /// Resolved without an answer from here.
    Gone,
}

/// What of the page there is room for: each of [`rooms`] gives up one thing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Room {
    /// Blank lines between closed decisions, and around the open one.
    between: bool,
    around: bool,
    /// Closed decisions on a line each.
    one_line: bool,
    /// The project's facts above the decisions.
    head: bool,
    /// How many of the two lines on where the project stands, when it has them.
    standing: usize,
    open: Fit,
}

impl Room {
    /// How [`App::page_head`] draws it.
    fn form(&self) -> u8 {
        match (self.one_line, self.head) {
            (_, false) => 2,
            (true, _) => 1,
            _ => 0,
        }
    }
}

/// Takes what gives way next.
type Give<'a> = dyn FnMut(&dyn Fn(&mut Room)) + 'a;

/// How the page is tried, in the order things give way until every decision is in sight. Neither
/// what a decision is called, what it needs nor its answers ever go. `narrow`: one line a closed
/// decision from the start; `short` or narrow: the project's own facts go before a decision's.
/// `given`: there is an answer on the line, so why another was suggested goes before the facts.
/// `dialog`: the open one is drawn as a dialog, with so many rows at most, and at least, of what was
/// said above it where not all of that fits.
fn rooms(narrow: bool, short: bool, given: bool, dialog: Option<(usize, usize)>) -> Vec<Room> {
    let mut r = Room {
        between: !narrow,
        around: true,
        one_line: narrow,
        head: true,
        standing: 2,
        open: Fit {
            said: dialog.map_or(0, |(most, _)| if most > 0 { ALL } else { 0 }),
            ..Fit::ALL
        },
    };
    let mut out = vec![r];
    let mut give = |f: &dyn Fn(&mut Room)| {
        f(&mut r);
        if out.last() != Some(&r) {
            out.push(r);
        }
    };
    if let Some((most, _)) = dialog {
        give(&|r| r.open.said = most);
    }
    if narrow {
        give(&|r| r.head = false);
    }
    give(&|r| r.between = false);
    give(&|r| r.around = false);
    give(&|r| r.open.gap = false);
    give(&|r| r.standing = 1);
    give(&|r| r.one_line = true);
    give(&|r| r.standing = 0);
    if short {
        give(&|r| r.head = false);
    }
    // Last of all a question loses what follows it, and then its own beginning.
    let asked = |give: &mut Give| {
        for n in [12, 8, 6, 4, 2, 1, 0] {
            give(&|r| r.open.after = n);
        }
        for n in [12, 8, 6, 5, 4, 3] {
            give(&|r| r.open.ask = n);
        }
    };
    if let Some((_, least)) = dialog.filter(|(most, _)| *most == ALL) {
        give(&|r| r.open.told = false);
        // What each option says of itself is worth less than two rows of what it is about.
        for n in [12, 8, 6, 5, 4, 3, 2] {
            give(&|r| r.open.said = n);
        }
        give(&|r| r.open.since = 1);
        give(&|r| r.open.facts = 0);
        give(&|r| r.open.why = false);
        give(&|r| r.open.about = false);
        give(&|r| r.open.here = false);
        give(&|r| r.open.asks = 1);
        give(&|r| r.open.asks = 0);
        asked(&mut give);
        give(&|r| r.open.said = 1);
        give(&|r| r.open.said = least);
        return out;
    }
    if let Some((_, least)) = dialog {
        give(&|r| r.open.said = r.open.said.min(2));
        give(&|r| r.open.table = false);
        give(&|r| r.open.said = r.open.said.min(1));
        give(&|r| r.open.told = false);
        give(&|r| r.open.since = 1);
        give(&|r| r.open.said = r.open.said.min(least));
        give(&|r| r.open.facts = 0);
        give(&|r| r.open.why = false);
        // The question and all of its options are worth more than what each says of itself.
        give(&|r| r.open.about = false);
        give(&|r| r.open.here = false);
        give(&|r| r.open.asks = 1);
        give(&|r| r.open.asks = 0);
        asked(&mut give);
        return out;
    }
    if given {
        give(&|r| r.open.why = false);
    }
    give(&|r| r.open.facts = 2);
    give(&|r| r.open.why = false);
    give(&|r| r.open.facts = 0);
    out
}

/// A block of the page: a decision, a row, or a line.
struct Block {
    sel: Option<Sel>,
    out: CardLines,
    /// A blank line above it, where there is room for them.
    gap: bool,
}

impl State {
    /// Whether the open page shows item `id`.
    pub(super) fn page_has(&self, id: i64) -> bool {
        self.page.as_ref().is_some_and(|p| p.order.contains(&id))
    }

    /// Whether item `id` was just taken off the list.
    pub(super) fn is_off(&self, id: i64) -> bool {
        self.off.contains_key(&id)
    }

    /// Whether a paste would start the writing: on a card, a decision or a session's row, with
    /// nothing being typed.
    pub fn pasting_starts(&self) -> bool {
        self.field.is_none() && self.confirm.is_none()
    }

    /// Whether the project page (not a card over it) is on screen.
    pub fn on_page(&self) -> bool {
        self.page.is_some() && !self.card_open()
    }
}

impl App {
    /// The page's project, as its key.
    fn page_key_of(&self) -> Option<Key> {
        let p = self.assistant.page.as_ref()?;
        Some((p.profile.clone(), p.project.clone()))
    }

    /// The decisions of `h` as a page opens with them: an answer ready first, then those with a
    /// guess, then the rest, then what is to be left alone, and last what its session was asked about
    /// first; in each the longest waiting first.
    pub(super) fn assistant_page_order<'a>(&self, h: &Has<'a>, now_ms: u64) -> Vec<&'a AItem> {
        let mut all = h.decisions.clone();
        all.sort_by_cached_key(|i| {
            // Asking first doesn't move it, before or after: only while its session is at that.
            let b = self.assistant_brief_alone(i, None, now_ms);
            let at = match (self.assistant_leaves(i), b.ready(), b.guesses()) {
                _ if self.ask_waits(i) => 4,
                (true, ..) => 3,
                (_, true, _) => 0,
                (_, _, true) => 1,
                _ => 2,
            };
            (at, i.created_at, i.id)
        });
        all
    }

    /// What a decision is called: its topic, else what it needs of the owner, or what its session left open.
    pub(super) fn assistant_title(&self, i: &AItem, now_ms: u64) -> String {
        self.title_as(i, now_ms, first_clause)
    }

    /// [`App::assistant_title`], with nothing cut from a sentence that stands for a topic.
    pub(super) fn assistant_whole_title(&self, i: &AItem, now_ms: u64) -> String {
        self.title_as(i, now_ms, one_line)
    }

    fn title_as(&self, i: &AItem, now_ms: u64, sentence: fn(&str) -> String) -> String {
        if SENT_KINDS.contains(&i.kind.as_str()) {
            return row_parts(i, None, None).0;
        }
        let b = self.assistant_brief_of(i, None, now_ms);
        if let Some(t) = b.topic {
            return t;
        }
        if b.needs.starts_with("Nothing") || b.needs.starts_with("I found no question") {
            let left = row_parts(i, self.assistant_open_of(i).as_ref(), None).0;
            // What a session left open is no sentence: a list, each thing of it told apart.
            return if has_question(i) {
                sentence(without_options(&left))
            } else {
                left
            };
        }
        sentence(without_options(&b.needs))
    }

    // -- opening and leaving --

    /// Open the page of project `key`.
    pub(super) fn open_page(&mut self, key: Key, now: Instant) {
        let now_ms = self.wall_ms();
        let has = self.assistant_has();
        let mut order: Vec<i64> = has.get(&key).map_or_else(Vec::new, |h| {
            self.assistant_page_order(h, now_ms)
                .iter()
                .map(|i| i.id)
                .collect()
        });
        let here = |i: &AItem| i.profile == key.0 && i.project == key.1;
        let st = &self.assistant;
        let mut items: HashMap<i64, AItem> = HashMap::new();
        // An answer still on its way, or back from it, has its line whatever the lists say.
        // So have words of the owner's own to one that closed before they were sent.
        let mine = (st.answered.iter())
            .filter(|a| a.way == Way::Sending)
            .map(|a| &a.item)
            .chain(st.returned.values().map(|r| &r.item))
            .chain(st.notes.iter().filter(|n| n.shows()).map(|n| &n.item))
            .chain(
                st.replies
                    .values()
                    .filter(|r| r.has_words())
                    .map(|r| &r.item),
            );
        // A session's own row has those to it.
        for i in mine.filter(|i| here(i) && i.id > 0) {
            items.insert(i.id, (**i).clone());
            if !order.contains(&i.id) {
                order.push(i.id);
            }
        }
        let quiet = order.is_empty();
        self.assistant.page = Some(Page {
            profile: key.0,
            project: key.1,
            order,
            todos: Vec::new(),
            todos_had: 0,
            items,
            cursor: None,
            came: HashSet::new(),
            off: HashSet::new(),
            last_x: Vec::new(),
            // With nothing to decide, what there is shows at once.
            open: if quiet {
                SECTIONS.into()
            } else {
                BTreeSet::new()
            },
            stays: HashMap::new(),
            read: HashMap::new(),
            quiet: now + AGREE_AFTER,
            quiet_tab: now + AGREE_AFTER,
            displaced: None,
            scroll: None,
        });
        self.help = false;
        // A hint of the first screen is done with (a click opens it too).
        self.drop_notice();
        self.assistant.slash = false;
        self.page_sync(now);
        if let Some(p) = &mut self.assistant.page {
            p.came.clear();
        }
        let written: Vec<String> = (self.assistant.says.keys())
            .filter(|id| self.session_out(id))
            .cloned()
            .collect();
        for id in written {
            self.page_stay(&id);
        }
        if quiet {
            let first = self.page_stops().into_iter().next();
            self.page_land(first, Some(now));
        } else {
            self.page_advance(None, now);
        }
    }

    /// Back to the projects, on the one left, in a fresh order. What is held goes now.
    fn close_page(&mut self) {
        let key = self.page_key_of();
        let st = &mut self.assistant;
        st.hurry();
        st.asks_read();
        st.page = None;
        st.card = None;
        st.stop_writing();
        self.help = false;
        self.home_reorder();
        self.assistant.sel = key.map(|(p, n)| Sel::Project(p, n));
        self.assistant_fix();
    }

    /// Follow the lists: new decisions go last, and a decision's item is as last listed.
    pub(super) fn page_sync(&mut self, now: Instant) {
        let Some(key) = self.page_key_of() else {
            return;
        };
        self.todos_sync(&key, now);
        let listed: Vec<AItem> = self
            .assistant_has()
            .get(&key)
            .map(|h| h.decisions.iter().map(|i| (*i).clone()).collect())
            .unwrap_or_default();
        let st = &mut self.assistant;
        let ov = st.overview.as_ref();
        let Some(p) = st.page.as_mut() else {
            return;
        };
        // A job that was put off has its line under its own heading, but for an answer to it.
        let jobs: Vec<i64> = (ov.iter().flat_map(|ov| &ov.jobs)).map(|i| i.id).collect();
        let out = |id: &i64| {
            let held = st.answered.iter().any(|a| a.item.id == *id);
            held || st.returned.contains_key(id) || st.notes.iter().any(|n| n.item.id == *id)
        };
        p.order.retain(|id| !jobs.contains(id) || out(id));
        let before = p.order.len();
        let p_cursor = p.cursor.clone();
        // A session that was asked first and asks again: its new question has the old one's place.
        let open = |id: &i64| {
            let lists = ov
                .iter()
                .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check));
            lists.clone().any(|i| i.id == *id && i.resolution.is_none())
        };
        // Nothing of the owner's is at the old one.
        let kept = |id: &i64| {
            let busy = st.field.is_some() || st.confirm.is_some() || st.compose.is_some();
            let on = p_cursor == Some(Sel::Item(*id));
            (on && (busy || st.card.as_ref().is_some_and(|c| c.full)))
                || st.answered.iter().any(|a| a.item.id == *id)
                || st.returned.contains_key(id)
                || st.notes.iter().any(|n| n.item.id == *id)
                || st.replies.get(id).is_some_and(Reply::has_words)
                || st.off.contains_key(id)
                || p.off.contains(id)
        };
        let mut again: Vec<(i64, i64)> = Vec::new();
        for i in listed.iter().filter(|i| !p.order.contains(&i.id)) {
            let old = p.order.iter().find(|id| {
                let was = p.items.get(id);
                let asked = |was: &AItem| was.ask.as_ref().is_some_and(|a| a.at.is_some());
                was.is_some_and(|w| w.session_id == i.session_id && asked(w))
                    && !again.iter().any(|(o, _)| o == *id)
                    && !open(id)
                    && !kept(id)
            });
            again.extend(old.map(|old| (*old, i.id)));
        }
        // Words that were queued and don't go have their decision's row, whatever became of that.
        for n in st.notes.iter().filter(|n| n.lost && n.item.id > 0) {
            let i = &n.item;
            if (&i.profile, &i.project) == (&key.0, &key.1) && !p.order.contains(&i.id) {
                p.order.push(i.id);
                p.items.insert(i.id, (**i).clone());
            }
        }
        let mut follow = None;
        for (old, new) in again {
            for id in p.order.iter_mut().filter(|id| **id == old) {
                *id = new;
            }
            if p.cursor == Some(Sel::Item(old)) {
                follow = Some(Sel::Item(new));
            }
        }
        for i in listed {
            if !p.order.contains(&i.id) {
                p.order.push(i.id);
                p.came.insert(i.id);
            }
            p.items.insert(i.id, i);
        }
        // The rest of its lines, where their item is listed elsewhere now.
        for i in ov.iter().flat_map(|ov| ov.items()) {
            if p.order.contains(&i.id) || p.cursor == Some(Sel::Item(i.id)) {
                p.items.insert(i.id, i.clone());
            }
        }
        if follow.is_some() {
            // Where the cursor was, it is another question: keys wait, as after a move of its own.
            self.page_land(follow, Some(now));
            self.page_displaced(now);
        }
        let Some(p) = self.assistant.page.as_ref() else {
            return;
        };
        let came: Vec<i64> = p.order.iter().skip(before).copied().collect();
        let cursor = p.cursor.clone();
        let mut gone = cursor
            .as_ref()
            .is_some_and(|c| !self.page_stops().contains(c));
        if gone && cursor == Some(Sel::Section(Section::Older)) {
            // There are fewer of them now: on their heading.
            self.page_land(Some(Sel::Section(Section::Other)), None);
            gone = !self.page_stops().contains(&Sel::Section(Section::Other));
        }
        // Something is being written or read about it: it stays, as a line that says it is
        // gone, and the words with it.
        let st = &mut self.assistant;
        let busy = st.here().is_some_and(|id| st.has_words(id))
            || st.writing()
            || st.card_open()
            || st.confirming();
        if let (true, Some(Sel::Item(id)), Some(p)) = (gone && busy, &cursor, st.page.as_mut()) {
            p.order.push(*id);
            gone = false;
        }
        // Nothing was left, and something came.
        let st = &self.assistant;
        let idle = st.reply().is_none() && !st.writing() && !st.card_open();
        let first = !came.is_empty() && self.page_open_ids().iter().all(|id| came.contains(id));
        // While the owner writes nothing moves: it does after.
        if (gone && !st.writing()) || (idle && first) {
            self.page_advance(None, now);
            self.page_displaced(now);
        }
    }

    /// Follow the flags of the page's sessions: one that is settled goes, new ones are last.
    fn todos_sync(&mut self, key: &Key, now: Instant) {
        let mut up: Vec<FleetSession> = self
            .assistant_has()
            .get(key)
            .map(|h| h.sessions.iter().map(|s| (*s).clone()).collect())
            .unwrap_or_default();
        up.retain(|s| s.info.needs_you.is_some());
        up.sort_by(todo_order);
        let mut up: Vec<(String, String, NeedsYou)> = up
            .into_iter()
            .filter_map(|s| Some((s.info.session_id, s.info.name, s.info.needs_you?)))
            .collect();
        let st = &mut self.assistant;
        let Some(p) = st.page.as_mut() else {
            return;
        };
        let at = match &p.cursor {
            Some(Sel::Todo(n)) => p.todos.iter().position(|t| t.n == *n),
            _ => None,
        };
        let was = at.map(|at| p.todos[at].clone());
        p.todos.retain_mut(|t| {
            let same =
                |u: &(String, String, NeedsYou)| u.0 == t.session_id && same_flag(&u.2, &t.flag);
            let Some(n) = up.iter().position(same) else {
                return t.sent.is_some();
            };
            // Up still or again, whatever became of its dismissal.
            (_, t.name, t.flag) = up.remove(n);
            t.sent = None;
            true
        });
        for (session_id, name, flag) in up {
            p.todos_had += 1;
            p.todos.push(Todo {
                n: p.todos_had,
                session_id,
                name,
                flag,
                sent: None,
            });
        }
        let gone = was.filter(|w| p.todo(w.n).is_none());
        let (Some(gone), Some(at)) = (gone, at) else {
            return;
        };
        let say = st.says.get(&gone.session_id);
        if say.is_some_and(|id| {
            st.field == Some(Field::Say(*id)) || st.replies.get(id).is_some_and(Reply::has_words)
        }) {
            // The owner's words are its session's: they go on at its row.
            let sel = self.session_sel(&gone.session_id);
            if let Some(p) = self.assistant.page.as_mut() {
                p.cursor = Some(sel);
            }
            return;
        }
        let next = p.todos.get(at).or(p.todos.last()).map(|t| Sel::Todo(t.n));
        if next.is_some() {
            self.page_land(next, Some(now));
            self.page_displaced(now);
        }
    }

    /// The to-dos of the page that are not dismissed.
    fn todos_open(&self) -> impl Iterator<Item = &Todo> {
        let todos = self.assistant.page.iter().flat_map(|p| &p.todos);
        todos.filter(|t| t.sent.is_none() && self.flag_held(&t.session_id, &t.flag).is_none())
    }

    /// The to-do under the page's cursor.
    fn todo_here(&self) -> Option<&Todo> {
        let p = self.assistant.page.as_ref()?;
        match p.cursor {
            Some(Sel::Todo(n)) => p.todo(n),
            _ => None,
        }
    }

    /// Whether that is one not dismissed yet.
    fn todo_here_open(&self) -> bool {
        let here = self.todo_here();
        here.is_some_and(|t| self.todos_open().any(|o| o.n == t.n))
    }

    /// The to-do whose line stands for session `id`: an open one, else the one dismissed last.
    fn todo_of(&self, id: &str) -> Option<&Todo> {
        let mut open = self.todos_open();
        let todos = || self.assistant.page.iter().flat_map(|p| &p.todos);
        (open.find(|t| t.session_id == id)).or_else(|| todos().rev().find(|t| t.session_id == id))
    }

    /// Whether the owner's words to the session of `t` are on its line: where the cursor is, else
    /// where the session has no other.
    fn todo_has_words(&self, t: &Todo) -> bool {
        match self.todo_here().filter(|on| on.session_id == t.session_id) {
            Some(on) => on.n == t.n,
            None => {
                self.todo_of(&t.session_id).is_some_and(|on| on.n == t.n)
                    && !self.has_row(&t.session_id)
            }
        }
    }

    /// Whether the page, or a card over it, shows the to-do `flag` makes.
    pub(in crate::fleet::view) fn page_shows(&self, session_id: &str, flag: &NeedsYou) -> bool {
        let of = |t: &Todo| t.session_id == session_id && same_flag(&t.flag, flag);
        let page = self.assistant.page.as_ref();
        page.is_some_and(|p| p.todos.iter().any(of))
    }

    /// The dismissal of `flag` was sent: its line says when.
    pub(in crate::fleet::view) fn page_dismissed(&mut self, session_id: &str, flag: &NeedsYou) {
        let at = self.wall_ms();
        let todos = self.assistant.page.iter_mut().flat_map(|p| &mut p.todos);
        for t in todos.filter(|t| t.session_id == session_id && same_flag(&t.flag, flag)) {
            t.sent = Some(at);
        }
    }

    /// `x` on a to-do: its flag is dismissed, in a moment.
    fn todo_dismiss(&mut self, t: &Todo, now: Instant) {
        self.help = false;
        let held = self.flag_held(&t.session_id, &t.flag).is_some();
        if held || t.sent.is_some() {
            let more = if held { ": u takes it back" } else { "" };
            self.set_status(format!("already dismissed{more}"), false, now);
        } else {
            self.hold_flag(&t.session_id, &t.flag, true, now);
        }
    }

    /// The to-do of the page dismissed last, while that is held, and when it goes.
    fn todo_held(&self) -> Option<(&Todo, Instant)> {
        let todos = self.assistant.page.iter().flat_map(|p| &p.todos);
        todos
            .filter_map(|t| Some((t, self.flag_held(&t.session_id, &t.flag)?)))
            .max_by_key(|(_, due)| *due)
    }

    /// The same, when that is what `u` takes back: no answer was held after it.
    fn undo_todo(&self) -> Option<(&Todo, Instant)> {
        let answer = self.assistant.held_until();
        self.todo_held().filter(|(_, due)| Some(*due) > answer)
    }

    /// Whether `u` has something held to take back: an answer or a dismissal.
    pub(super) fn page_holding(&self) -> bool {
        self.assistant_holding() || self.todo_held().is_some()
    }

    // -- what is on it --

    fn page_stand(&self, id: i64) -> Stand<'_> {
        let st = &self.assistant;
        if st.returned.contains_key(&id) {
            return Stand::Returned;
        }
        if let Some(a) = st.answer_of(id) {
            return Stand::Answered(a);
        }
        if st.noted(id) {
            return Stand::Queued;
        }
        if st.is_off(id) {
            return Stand::Off;
        }
        match st.listed(id) {
            Some(i) if SENT_KINDS.contains(&i.kind.as_str()) => Stand::Theirs,
            Some(i) if i.resolution.is_none() => Stand::Open,
            _ if st.page.as_ref().is_some_and(|p| p.off.contains(&id)) => Stand::Off,
            _ => Stand::Gone,
        }
    }

    /// The page's decisions the owner still has to settle, in order.
    fn page_open_ids(&self) -> Vec<i64> {
        let ids = self.assistant.page.iter().flat_map(|p| p.order.clone());
        ids.filter(|id| match self.page_stand(*id) {
            // Not one whose session was asked first and is at work on that.
            Stand::Open | Stand::Returned => self
                .assistant
                .listed(*id)
                .is_some_and(|i| i.resolution.is_none() && !self.ask_waits(i)),
            _ => false,
        })
        .collect()
    }

    /// How many notes of the page's project are lost.
    fn page_lost(&self) -> usize {
        let Some(key) = self.page_key_of() else {
            return 0;
        };
        let here = |i: &AItem| i.profile == key.0 && i.project == key.1;
        let notes = self.assistant.notes.iter();
        notes.filter(|n| n.lost && here(&n.item)).count()
    }

    /// The page's decisions whose session was asked first and has not come back, or is being asked.
    fn page_asked_ids(&self) -> Vec<i64> {
        let ids = self.assistant.page.iter().flat_map(|p| p.order.clone());
        ids.filter(|id| match self.page_stand(*id) {
            Stand::Answered(a) => a.words.reply.asking().is_some(),
            Stand::Open | Stand::Returned => {
                (self.assistant.listed(*id)).is_some_and(|i| self.ask_waits(i))
            }
            _ => false,
        })
        .collect()
    }

    /// A section's rows, with how many there are.
    fn page_section(&self, s: Section) -> Vec<Sel> {
        let Some(key) = self.page_key_of() else {
            return Vec::new();
        };
        let all = self.assistant_has();
        let Some(h) = all.get(&key) else {
            return Vec::new();
        };
        let items = |list: &[&AItem]| -> Vec<Sel> {
            list.iter()
                .filter(|i| !self.assistant.page_has(i.id))
                .map(|i| Sel::Item(i.id))
                .collect()
        };
        match s {
            Section::ToCheck => items(&h.to_check),
            Section::Handled => items(&h.handled),
            Section::Jobs => items(&h.jobs),
            Section::Working | Section::Other => {
                let mut rows: Vec<(Stay, String)> = (h.sessions.iter())
                    .filter_map(|s| Some((self.session_stay(h, s)?, s.info.session_id.clone())))
                    .chain(self.sessions_gone(&key, h))
                    .filter(|(stay, _)| stay.section == s)
                    .collect();
                if s == Section::Other {
                    rows.sort_by_key(|(stay, _)| {
                        let (asks, stopped) = stay.place;
                        (!asks, std::cmp::Reverse(stopped))
                    });
                }
                rows.into_iter().map(|(_, id)| Sel::Session(id)).collect()
            }
            Section::Older => Vec::new(),
        }
    }

    /// The rows of an open section, and how many more there are. Never left out: a session that
    /// asks, one with the owner's words, and the row under the cursor.
    fn page_rows(&self, s: Section) -> (Vec<Sel>, usize) {
        let mut rows = self.page_section(s);
        let page = self.assistant.page.as_ref();
        let all = page.is_none_or(|p| p.open.contains(&Section::Older));
        if s != Section::Other || all {
            return (rows, 0);
        }
        let of = rows.len();
        let mut n = 0;
        rows.retain(|sel| {
            n += 1;
            let Sel::Session(id) = sel else {
                return true;
            };
            let st = &self.assistant;
            let said = |id: &String| st.says.get(id).is_some_and(|say| st.taken(*say));
            n <= OTHER_MOST
                || self.page_on(id)
                || self.session_out(id)
                || said(id)
                || (self.assistant_session(id)).is_some_and(|s| needs_input(&s.info))
        });
        let left = of - rows.len();
        (rows, left)
    }

    /// Whether the page's cursor is on session `id`.
    fn page_on(&self, id: &str) -> bool {
        let cursor = self.assistant.page.as_ref().and_then(|p| p.cursor.as_ref());
        matches!(cursor, Some(Sel::Session(on)) if on == id)
    }

    /// Where the row of session `s` is; `None` for one that has a line among the to-dos, the decisions,
    /// the owner's jobs or under To check. One with a to-do that also asks something has its row for that, where no
    /// decision has it.
    fn session_stay(&self, h: &Has, s: &FleetSession) -> Option<Stay> {
        let id = &s.info.session_id;
        let p = self.assistant.page.as_ref()?;
        let out = self.session_out(id);
        let asks = needs_input(&s.info);
        // Its to-do has the owner's words too, unless they are at the row.
        let todo = !self.page_on(id) && self.todo_of(id).is_some();
        if let Some(stay) = p
            .stays
            .get(id)
            .filter(|_| !todo && (out || self.page_on(id)))
        {
            return Some(*stay);
        }
        let place = (asks, work_age(&s.info).unwrap_or(0));
        let stay = |section| Some(Stay { section, place });
        // One that was put off has its line under Your jobs.
        let decides = (h.decisions.iter().chain(&h.jobs)).any(|i| i.session_id == *id);
        if todo && (!asks || decides) {
            return None;
        }
        if p.project.is_empty() {
            // All of them: each has its own level and care to set.
            return stay(Section::Working).filter(|_| out || !decides);
        }
        let has_line = || {
            let mine = |i: &AItem| i.session_id == *id;
            // Not one that is off the list or was resolved: nothing can be written there.
            let lines = p.order.iter().filter(|n| {
                self.page_item(**n).is_some_and(|i| mine(&i))
                    && !matches!(self.page_stand(**n), Stand::Off | Stand::Gone)
            });
            let check = h.to_check.iter().any(|i| mine(i));
            decides || check || lines.count() > 0
        };
        if (!out || todo) && has_line() {
            return None;
        }
        // A flag that is up has its own line, or is being dismissed.
        stay(match work_group(&s.info) {
            Group::Working => Section::Working,
            _ => Section::Other,
        })
    }

    /// Whether session `s` has a row on the page.
    fn has_row(&self, id: &str) -> bool {
        let all = self.assistant_has();
        let h = self.page_key_of().and_then(|k| all.get(&k));
        let s = h.and_then(|h| h.sessions.iter().find(|s| s.info.session_id == id));
        s.zip(h)
            .is_some_and(|(s, h)| self.session_stay(h, s).is_some())
    }

    /// Where the owner's words to session `id` are: its row, which stays and is in sight then, or its
    /// to-do.
    fn session_sel(&mut self, id: &str) -> Sel {
        if let Some(t) = self.todo_of(id).filter(|_| !self.has_row(id)) {
            return Sel::Todo(t.n);
        }
        self.page_stay(id);
        if let Some(p) = self.assistant.page.as_mut() {
            let other = match p.project.is_empty() {
                true => Section::Working,
                false => Section::Other,
            };
            p.open.insert(p.stays.get(id).map_or(other, |s| s.section));
        }
        Sel::Session(id.to_owned())
    }

    /// Keep the row of session `id` where it is now ([`Page::stays`]).
    fn page_stay(&mut self, id: &str) {
        let Some(key) = self.page_key_of() else {
            return;
        };
        let all = self.assistant_has();
        let h = all.get(&key);
        let s = h.and_then(|h| h.sessions.iter().find(|s| s.info.session_id == id));
        let stay = s.zip(h).and_then(|(s, h)| self.session_stay(h, s));
        if let (Some(stay), Some(p)) = (stay, self.assistant.page.as_mut()) {
            p.stays.entry(id.to_owned()).or_insert(stay);
        }
    }

    /// Whether the owner has words for session `id` that are not with it yet, or writes some.
    fn session_out(&self, id: &str) -> bool {
        let st = &self.assistant;
        st.says.get(id).is_some_and(|id| {
            let out = |a: &Answered| !matches!(a.way, Way::Sent { .. });
            st.has_words(*id)
                || st.says_at(*id)
                || st.returned.contains_key(id)
                || st.note_shows(*id)
                || st.answer_of(*id).is_some_and(out)
        })
    }

    /// The sessions of project `key` that are no longer in the fleet, or offline, and have such
    /// words.
    fn sessions_gone(&self, key: &Key, h: &Has) -> Vec<(Stay, String)> {
        let mut gone: Vec<String> = (self.assistant.says.iter())
            .filter(|(sid, id)| {
                self.say_item_of(**id)
                    .is_some_and(|i| i.profile == key.0 && i.project == key.1)
                    && !h.sessions.iter().any(|s| s.info.session_id == **sid)
                    && self.session_out(sid)
            })
            .map(|(sid, _)| sid.clone())
            .collect();
        gone.sort();
        let stays = self.assistant.page.as_ref().map(|p| &p.stays);
        let was = |id: &String| {
            let section = if key.1.is_empty() {
                Section::Working
            } else {
                Section::Other
            };
            let place = (false, 0);
            let stay = stays.and_then(|s| s.get(id).copied());
            stay.unwrap_or(Stay { section, place })
        };
        gone.into_iter().map(|id| (was(&id), id)).collect()
    }

    /// The item that stands for a session the owner wrote to.
    fn say_item_of(&self, id: i64) -> Option<&AItem> {
        let st = &self.assistant;
        (st.replies.get(&id).map(|r| &*r.item))
            .or_else(|| st.answer_of(id).map(|a| &*a.item))
            .or_else(|| st.returned.get(&id).map(|r| &*r.item))
            .or_else(|| st.notes_of(id).next().map(|n| &*n.item))
    }

    /// Where the cursor can rest, in the order they show.
    fn page_stops(&self) -> Vec<Sel> {
        let Some(p) = &self.assistant.page else {
            return Vec::new();
        };
        let todos = p.todos.iter().map(|t| Sel::Todo(t.n));
        let mut out: Vec<Sel> = todos
            .chain(p.order.iter().map(|id| Sel::Item(*id)))
            .collect();
        for s in SECTIONS {
            let (rows, older) = self.page_rows(s);
            if rows.is_empty() {
                continue;
            }
            out.push(Sel::Section(s));
            if p.open.contains(&s) {
                out.extend(rows);
                out.extend((older > 0).then_some(Sel::Section(Section::Older)));
            }
        }
        out
    }

    /// The item under the page's cursor, as the lists have it or as last seen.
    pub(super) fn page_item(&self, id: i64) -> Option<AItem> {
        let st = &self.assistant;
        if st.card.as_ref().is_some_and(|c| c.id == id) {
            if let Some(i) = st.card_item() {
                return Some(i);
            }
        }
        st.listed(id)
            .cloned()
            .or_else(|| st.page.as_ref()?.items.get(&id).cloned())
            .or_else(|| st.returned.get(&id).map(|r| (*r.item).clone()))
            .or_else(|| st.answer_of(id).map(|a| (*a.item).clone()))
            .or_else(|| st.replies.get(&id).map(|r| (*r.item).clone()))
            .or_else(|| st.notes_of(id).next().map(|n| (*n.item).clone()))
    }

    /// The PR `b` opens for a decision: the one to look at first, else the one its summary
    /// names, else the newest open one, else the newest draft.
    pub(super) fn page_pr(&self, i: &AItem, b: &Brief) -> Option<PrInfo> {
        let open = self.assistant_open_of(i)?;
        let ok: Vec<&PrInfo> = open.prs.iter().filter(|p| safe_url(&p.url)).collect();
        let said = format!("{} {}", b.look_first.as_deref().unwrap_or(""), b.going_on);
        let named = said
            .split(|c: char| !(c.is_ascii_digit() || c == '#'))
            .filter_map(|w| w.strip_prefix('#')?.parse::<u64>().ok())
            .find_map(|n| ok.iter().find(|p| p.number == n));
        let newest = |draft: bool| {
            ok.iter()
                .filter(|p| is_draft(p) == draft)
                .max_by_key(|p| p.number)
        };
        named
            .or_else(|| newest(false))
            .or_else(|| newest(true))
            .map(|p| (*p).clone())
    }

    // -- the cursor --

    /// Put the cursor on `sel`. What was given at the decision it leaves stays there. `landed`: when
    /// it lands there by itself, so `tab` and `enter` wait, and answers that came back or were
    /// given earlier wait for `tab`: they are never one `enter` away from going. `None` for a move of the
    /// owner's own, which ends the wait of the keys that act at once.
    fn page_land(&mut self, sel: Option<Sel>, landed: Option<Instant>) {
        let st = &mut self.assistant;
        st.stop_writing();
        st.arrived = landed.map(|t| t + super::dialog::ARRIVED);
        // Answers that came back and are as they were wait for `tab` again.
        if let Some(id) = st.here() {
            st.dialog_left(id);
            let as_sent = st.returned.get(&id).map(|r| &r.words.text);
            let now = st.replies.get(&id).map(Reply::text);
            if now
                .as_ref()
                .is_some_and(|t| t.is_empty() || Some(t) == as_sent)
                && st
                    .replies
                    .get(&id)
                    .is_some_and(|r| r.kept().is_empty() && r.ask.is_none())
            {
                st.replies.remove(&id);
            }
        }
        st.leaving = false;
        st.enter_after = None;
        let Some(p) = st.page.as_mut() else {
            return;
        };
        match landed {
            Some(t) => {
                p.quiet = t + AGREE_AFTER;
                p.quiet_tab = p.quiet;
            }
            None => p.displaced = None,
        }
        if let Some(Sel::Item(id)) = &sel {
            let listed = st
                .overview
                .iter()
                .flat_map(|ov| ov.items().find(|i| i.id == *id));
            p.items.extend(listed.map(|i| (*id, i.clone())));
        }
        p.cursor.clone_from(&sel);
        p.scroll = None;
        if let Some(mut old) = st.card.take() {
            old.scroll = 0;
            old.moved = false;
            old.full = false;
            p.read.insert(old.id, old);
        }
        if let Some(Sel::Item(id)) = sel {
            let mut card = p.read.remove(&id).unwrap_or_else(|| Card::new(id));
            card.full = false;
            card.opened = landed;
            card.since = Instant::now();
            st.card = Some(card);
        }
        if let Some(id) = st.here() {
            // Answers that wait there were given to what it showed then.
            if !st.fills.get(&id).is_some_and(|f| f.kept()) {
                st.shown.remove(&id);
            }
            st.dialog_landed(id, landed.is_some());
        }
        if let (Some(id), true) = (st.here(), landed.is_some()) {
            if let Some(r) = st.replies.get_mut(&id) {
                r.asleep = true;
            }
        }
        // The row it comes to stays there, and the ones left behind go where they belong now.
        let left: Vec<String> = (self.assistant.page.iter())
            .flat_map(|p| p.stays.keys())
            .filter(|id| !self.page_on(id) && !self.session_out(id))
            .cloned()
            .collect();
        if let Some(p) = self.assistant.page.as_mut() {
            p.stays.retain(|id, _| !left.contains(id));
            if let Some(Sel::Session(id)) = p.cursor.clone() {
                self.page_stay(&id);
            }
        }
        let st = &self.assistant;
        let now = landed.unwrap_or_else(Instant::now);
        if let Some(id) = st.here().filter(|_| landed.is_none()) {
            self.take_up(id, now);
        }
        self.reply_fit(now);
    }

    /// The cursor moved on by itself: keys that act at once wait.
    fn page_displaced(&mut self, now: Instant) {
        if let Some(p) = self.assistant.page.as_mut() {
            p.displaced = Some(now + DISPLACED_FOR);
        }
    }

    /// The cursor moved on because of what the owner did: a shorter wait, and for `enter` and
    /// `tab` only a pause.
    fn page_moved_on(&mut self, now: Instant) {
        if let Some(p) = self.assistant.page.as_mut() {
            p.quiet = now + REPEAT_GAP;
            p.quiet_tab = now + REPEAT_GAP;
            p.displaced = Some(now + OWN_MOVE_FOR);
        }
        // The page's own waits say it, not the card's.
        if let Some(c) = self.assistant.card.as_mut() {
            c.opened = None;
        }
    }

    /// Whether keys that act at once are ignored now; says so. Each one ignored puts the end
    /// off a little, so holding a key down acts once.
    fn page_guarded(&mut self, now: Instant) -> bool {
        let until = self
            .assistant
            .page
            .as_mut()
            .and_then(|p| p.displaced.as_mut());
        let Some(until) = until.filter(|t| now < **t) else {
            return false;
        };
        *until = (*until).max(now + REPEAT_GAP);
        self.set_status("the page just moved on: move or press again", false, now);
        true
    }

    /// The cursor goes on by itself, to the next open decision after `id` (round to the first):
    /// one whose answer came back only when there is no other. With none left it rests on `id`.
    pub(super) fn page_advance(&mut self, id: Option<i64>, now: Instant) {
        let open = self.page_open_ids();
        let order = self
            .assistant
            .page
            .as_ref()
            .map(|p| p.order.clone())
            .unwrap_or_default();
        let at = id.and_then(|id| order.iter().position(|x| *x == id));
        let (before, after) = match at {
            Some(at) => (&order[..at], &order[at + 1..]),
            None => (&[][..], &order[..]),
        };
        let mut round = after
            .iter()
            .chain(before)
            .filter(|x| open.contains(x) && Some(**x) != id);
        let next = round
            .clone()
            .find(|x| !self.assistant.returned.contains_key(x))
            .or_else(|| round.next())
            .copied()
            .or(id.filter(|_| at.is_some()))
            // Words that were queued and don't go need the owner too.
            .or_else(|| {
                let lost = |x: &&i64| self.assistant.note_lost(**x);
                order.iter().find(lost).copied()
            })
            // On a page where every session was asked: one of those.
            .or_else(|| self.page_asked_ids().first().copied());
        self.page_land(next.map(Sel::Item), Some(now));
        if id.is_some() {
            self.page_moved_on(now);
        }
    }

    /// `↑`, `↓` and the wheel.
    pub(super) fn page_move(&mut self, delta: isize) {
        let stops = self.page_stops();
        if stops.is_empty() {
            return;
        }
        let last = stops.len() as isize - 1;
        let at = self
            .assistant
            .page
            .as_ref()
            .and_then(|p| p.cursor.as_ref())
            .and_then(|c| stops.iter().position(|s| s == c));
        let to = match at {
            Some(at) => (at as isize).saturating_add(delta).clamp(0, last),
            None if delta > 0 => 0,
            None => last,
        };
        if at != Some(to as usize) {
            self.page_land(Some(stops[to as usize].clone()), None);
        }
    }

    /// The wheel: not while something is typed or asked.
    pub(super) fn page_wheel(&mut self, delta: isize) {
        let st = &self.assistant;
        if st.confirm.is_none() && st.picker.is_none() && !st.writing() {
            self.page_move(delta);
        }
    }

    /// Scroll a decision taller than the screen by `by` lines, or screens (`pages`). Whether there
    /// was any to scroll.
    pub(super) fn page_scroll(&mut self, by: isize, pages: bool, now: Instant) -> bool {
        // As much as shows now.
        let d = self.assistant_page(self.width as usize, self.page + 1, self.wall_ms(), now);
        let by = if pages { by * d.step as isize } else { by };
        let to = (d.at as isize).saturating_add(by).clamp(0, d.over as isize) as usize;
        let Some(p) = self.assistant.page.as_mut().filter(|_| to != d.at) else {
            return false;
        };
        p.scroll = Some(to);
        true
    }

    /// The page follows what the keys act on again, wherever the owner scrolled it.
    pub(super) fn page_follow(&mut self) {
        if let Some(p) = self.assistant.page.as_mut() {
            p.scroll = None;
        }
    }

    /// The arrows while y/n is asked: all of what goes out can be read.
    pub(super) fn asked_scroll(&mut self, by: isize, pages: bool, now: Instant) {
        if self.assistant.card_open() {
            let step = if pages { self.page.max(1) as isize } else { 1 };
            self.card_scroll(by * step);
        } else {
            self.page_scroll(by, pages, now);
        }
    }

    /// `pgup` and `pgdn`: through a decision taller than the screen, else several rows on.
    fn page_page(&mut self, down: bool, now: Instant) {
        if !self.page_scroll(if down { 1 } else { -1 }, true, now) {
            self.page_move(if down { 5 } else { -5 });
        }
    }

    /// An answer came back to a decision of the page. The cursor stays as it is, but where it is
    /// on that decision (or nowhere) with nothing given there.
    pub(super) fn page_came_back(&mut self, id: i64, now: Instant) {
        let st = &self.assistant;
        let cursor = st.page.as_ref().and_then(|p| p.cursor.clone());
        let idle = st.reply().is_none() && !st.writing() && !st.confirming();
        if idle && (cursor.is_none() || cursor == Some(Sel::Item(id))) {
            self.page_land(Some(Sel::Item(id)), Some(now));
        }
    }

    // -- the mouse --

    /// A left click in the mode: a project opens its page, a decision or a row gets the cursor,
    /// a section opens or closes. It never agrees, picks or sends.
    pub fn assistant_click(&mut self, sel: Sel, now: Instant) {
        let st = &self.assistant;
        if st.confirm.is_some() || st.picker.is_some() || st.compose.is_some() || st.card_open() {
            return;
        }
        if let Sel::Project(..) = sel {
            if st.page.is_none() {
                self.assistant.sel = Some(sel);
                self.assistant_fix();
                self.home_open(now);
            }
            return;
        }
        let at = st.page.as_ref().and_then(|p| p.cursor.as_ref()) == Some(&sel);
        if let Sel::Section(s) = sel {
            self.page_toggle(s);
            if s == Section::Older {
                return;
            }
        }
        if !at {
            self.page_land(Some(sel), None);
        }
    }

    fn page_toggle(&mut self, s: Section) {
        if s == Section::Older {
            // Its line goes: on to the first row that was behind it.
            let was = self.page_rows(Section::Other).0;
            if let Some(p) = self.assistant.page.as_mut() {
                p.open.insert(s);
            }
            let rows = self.page_rows(Section::Other).0;
            let first = rows.into_iter().find(|r| !was.contains(r));
            self.page_land(first, None);
            return;
        }
        if let Some(p) = self.assistant.page.as_mut() {
            if !p.open.remove(&s) {
                p.open.insert(s);
            }
        }
    }

    // -- the keys --

    /// Whether the owner can write where the cursor is: a decision, one already answered (more
    /// words for its session), or a session.
    pub fn page_can_write(&self) -> bool {
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return self.session_can_say();
        };
        match self.page_stand(id) {
            Stand::Open | Stand::Returned | Stand::Theirs | Stand::Queued => true,
            Stand::Answered(a) => a.way.there(),
            Stand::Off | Stand::Gone => false,
        }
    }

    /// Whether this `tab` or `enter` comes too soon after the page opened or the cursor moved by
    /// itself; says so.
    fn page_dropped(&mut self, tab: bool, now: Instant) -> bool {
        let Some(p) = self.assistant.page.as_mut() else {
            return false;
        };
        let until = if tab { &mut p.quiet_tab } else { &mut p.quiet };
        if now >= *until {
            return false;
        }
        *until = (*until).max(now + REPEAT_GAP);
        let text = if p.displaced.is_some() {
            "the page just moved on: move or press again"
        } else {
            "the page just changed: press again"
        };
        self.set_status(text, false, now);
        true
    }

    pub(super) fn page_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('s') {
            self.switch_view();
            return Action::None;
        }
        if let Some(a) = self.dialog_key(key, now) {
            return a;
        }
        if self.assistant.writing() {
            return self.say_key(key, now);
        }
        match key.code {
            KeyCode::Esc if self.help => self.help = false,
            KeyCode::Esc if self.reply_esc(now) => {}
            KeyCode::Esc => self.close_page(),
            KeyCode::Left if key.modifiers.is_empty() => self.close_page(),
            KeyCode::Right if key.modifiers.is_empty() => return self.page_deeper(now),
            KeyCode::Up if key.modifiers.is_empty() => self.page_move(-1),
            KeyCode::Down if key.modifiers.is_empty() => self.page_move(1),
            KeyCode::PageUp => self.page_page(false, now),
            KeyCode::PageDown => self.page_page(true, now),
            KeyCode::Home => self.page_move(isize::MIN / 2),
            KeyCode::End => self.page_move(isize::MAX / 2),
            KeyCode::Backspace => self.part_back(),
            KeyCode::Tab => return self.page_agree(now),
            KeyCode::Enter => return self.page_send(now),
            KeyCode::Char(c) if !ctrl && !alt => return self.page_letter(c, now),
            // An image where nothing is written yet starts that.
            KeyCode::Char('v') if ctrl => return Action::PasteImage,
            _ => {}
        }
        Action::None
    }

    /// `→`: one step in. A section opens or closes, a decision shows its card, a working
    /// session opens.
    pub(super) fn page_deeper(&mut self, now: Instant) -> Action {
        match self.assistant.page.as_ref().and_then(|p| p.cursor.clone()) {
            Some(Sel::Section(s)) => self.page_toggle(s),
            Some(Sel::Session(_) | Sel::Todo(_)) => return self.open_here(now),
            Some(Sel::Item(id)) => {
                if self.assistant.listed(id).is_none() || self.assistant.taken(id) {
                    self.set_status("nothing left to read here: o opens the session", false, now);
                    return Action::None;
                }
                // What is held keeps its 5 seconds: `u` takes it back on the card too.
                let st = &mut self.assistant;
                // The card reads its session again: the page's reading may be old.
                let mut card = Card::new(id);
                card.full = true;
                card.opened = Some(now);
                st.card = Some(card);
                self.help = false;
            }
            _ => {}
        }
        Action::None
    }

    /// Open the session whose row or to-do the cursor is on.
    fn open_here(&mut self, now: Instant) -> Action {
        let p = self.assistant.page.as_ref();
        match p.and_then(|p| p.session_here()).map(str::to_owned) {
            Some(id) => self.open_session(&id, now),
            None => Action::None,
        }
    }

    /// The full card closes: back on its decision.
    pub(super) fn card_close(&mut self) {
        let sel = self.assistant.page.as_ref().and_then(|p| p.cursor.clone());
        self.help = false;
        self.page_land(sel, None);
    }

    fn page_letter(&mut self, c: char, now: Instant) -> Action {
        let cursor = self.assistant.page.as_ref().and_then(|p| p.cursor.clone());
        if matches!(c, 't' | 'l' | 'L' | 'c' | 'x' | 'k' | 'b') && self.page_guarded(now) {
            return Action::None;
        }
        match c {
            '?' => self.help = !self.help,
            '/' => self.line_open(now),
            'p' | 'P' => self.set_status("← back first", false, now),
            'l' => return self.assistant_level(false, now),
            'L' => return self.assistant_level(true, now),
            'c' => return self.assistant_care(now),
            'u' => return self.page_undo(now),
            'o' => {
                let session = match cursor {
                    Some(Sel::Session(_) | Sel::Todo(_)) => return self.open_here(now),
                    Some(Sel::Item(id)) => self.page_item(id).map(|i| i.session_id),
                    _ => None,
                };
                return match session {
                    Some(id) => self.open_session(&id, now),
                    None => {
                        self.set_status("pick a decision first", false, now);
                        Action::None
                    }
                };
            }
            // As on a decision, words that don't go are cleared before its own `x`; a note that only
            // waits is no reason to keep a to-do.
            'x' if (!self.todo_here_open() || self.lost_here().is_some())
                && self.clear_note(now) => {}
            ' ' | 'r' => {
                if let Some(id) = self.lost_to_take() {
                    self.take_lost(id);
                } else if self.page_can_write() {
                    self.say_open();
                } else {
                    self.set_status(self.page_no_write(), false, now);
                }
            }
            'b' => {
                let i = self.assistant.card.as_ref().map(|c| c.id);
                let pr = i.and_then(|id| self.page_item(id)).and_then(|i| {
                    let b = self.assistant_brief_of(&i, self.assistant.card.as_ref(), 0);
                    self.page_pr(&i, &b)
                });
                return match pr {
                    Some(p) => Action::OpenUrl(p.url),
                    None => {
                        self.set_status("no pull request to open here", true, now);
                        Action::None
                    }
                };
            }
            'x' if self.todo_here().is_some() => {
                if let Some(t) = self.todo_here().cloned() {
                    self.todo_dismiss(&t, now);
                }
            }
            _ => {
                let open = self.assistant.card.as_ref().is_some_and(|c| {
                    matches!(
                        self.page_stand(c.id),
                        Stand::Open | Stand::Returned | Stand::Theirs
                    )
                });
                if open {
                    if let Some(a) = self.card_command(c, now) {
                        return a;
                    }
                }
                self.set_status(
                    if open {
                        "press space to write"
                    } else {
                        self.page_no_write()
                    },
                    false,
                    now,
                );
            }
        }
        Action::None
    }

    /// The item under the cursor, where `space` takes up what was queued and doesn't go: not while
    /// other words of the owner's are on their way from there.
    fn lost_to_take(&self) -> Option<i64> {
        let id = self.lost_here()?;
        let closed = matches!(self.page_stand(id), Stand::Gone | Stand::Off);
        (closed || self.page_can_write()).then_some(id)
    }

    fn page_no_write(&self) -> &'static str {
        match self.assistant.card.as_ref().map(|c| self.page_stand(c.id)) {
            Some(Stand::Answered(a)) if matches!(a.way, Way::Held { .. }) => {
                match a.words.reply.asking() {
                    Some(_) => "u takes the ask back first",
                    None => "u takes the answer back first",
                }
            }
            Some(Stand::Answered(a)) if a.way == Way::Sending => "the answer is on its way",
            Some(Stand::Answered(_) | Stand::Queued) => "answered: space says more",
            Some(_) => "this one is no longer open",
            None if self.todo_here_open() && self.page_can_write() => NO_ANSWER,
            None if self.assistant.here().is_some() => "u takes the words back first",
            None => "pick a decision first",
        }
    }

    /// Whether `u` is a key now, and not a letter or left out.
    fn undo_works(&self) -> bool {
        let st = &self.assistant;
        !st.writing() && !st.confirming() && st.picker.is_none() && !self.in_field()
    }

    /// The key that takes an answer back on its own row: where `esc` has to come first, that too.
    fn undo_key_of(&self, width: usize) -> &'static str {
        let st = &self.assistant;
        match self.undo_works() {
            true if width < WIDE => " · u undo",
            true => " · u take it back",
            false if st.confirming() => "",
            false => ESC_FIRST,
        }
    }

    /// The keys that fit, with what `u` takes back as far as nothing that stays gives way to it.
    fn fit_undo(&self, mut keys: Vec<(String, u8)>, room: usize, now: Instant) -> String {
        if self.in_field() {
            // A letter is text there.
            let letter = |k: &str| {
                let key = k.split(' ').next().unwrap_or_default();
                key == "?" || (key.len() == 1 && key.bytes().all(|b| b.is_ascii_alphabetic()))
            };
            keys.retain(|(k, _)| k == TAKE || !letter(k));
        }
        let esc = if self.in_field() { "esc, " } else { "" };
        let first = |t: String| {
            let t = t.replacen(TAKE, &format!("{esc}{TAKE}"), 1);
            t.replacen("u undo", &format!("{esc}u undo"), 1)
        };
        first(self.fit_taken(keys, room - esc.len().min(room), now))
    }

    fn fit_taken(&self, keys: Vec<(String, u8)>, room: usize, now: Instant) -> String {
        let with = |take: String| {
            let mut keys = keys.clone();
            for (k, _) in keys.iter_mut().filter(|(k, _)| k == TAKE) {
                k.clone_from(&take);
            }
            let all: usize = (keys.iter().filter(|(_, d)| *d == 0))
                .map(|(k, _)| k.width() + 3)
                .sum();
            (all <= room + 3).then(|| fit_keys(keys, room))
        };
        let plain = fit_keys(keys.clone(), room);
        if !keys.iter().any(|(k, _)| k == TAKE) {
            return plain;
        }
        let count = |t: &str| t.split(" · ").count();
        let left = self.undo_left(now);
        let named = |max| with(format!("{}{left}", self.undo_says(max)));
        let Some(least) = named(NAME_MIN) else {
            let says = self.undo_says(NAME_MIN);
            if let Some(all) = with(says.clone()) {
                return all;
            }
            // What it does goes before every other key.
            let short = says.replacen(TAKE, "u undo", 1);
            let fits = [says, short].into_iter().find(|t| t.width() <= room);
            let Some(mut out) = fits else {
                return plain;
            };
            let stay = keys.iter().filter(|(k, d)| *d == 0 && k != TAKE);
            for (k, _) in stay.rev() {
                if out.width() + 3 + k.width() <= room {
                    out = format!("{out} · {k}");
                }
            }
            return out;
        };
        // More of a name only where no key goes for it.
        let long = (NAME_MIN + 1..=24).rev().filter_map(named);
        let mut long = long.filter(|t| count(t) == count(&least));
        long.next().unwrap_or(least)
    }

    /// The answer `u` takes back.
    fn undo_of(&self) -> Option<&Answered> {
        let held = |a: &&Answered| matches!(a.way, Way::Held { now: false, .. });
        self.assistant.answered.iter().rev().find(held)
    }

    /// `u` in a footer while an answer or a dismissal is held: with what that does, or its words, as its row may be
    /// out of sight. `max`: how much of a name there is room for.
    fn undo_says(&self, max: usize) -> String {
        if let Some((t, _)) = self.undo_todo() {
            let what = cut_cols(&plain(&t.flag.what), max);
            return format!("{TAKE}: dismisses \"{what}\"");
        }
        let says = self.undo_of().map(|a| {
            let asks = a.words.asks();
            let words = || format!("\"{}\"", cut_cols(&one_line(&a.words.text), max));
            match a.words.reply.asking() {
                Some(what) => asking_words(what),
                None => asks
                    .and_then(|asks| asks.briefly(max))
                    .unwrap_or_else(words),
            }
        });
        says.map_or_else(|| TAKE.to_owned(), |says| format!("{TAKE}: {says}"))
    }

    /// How long it does, where that is known.
    fn undo_left(&self, now: Instant) -> String {
        let answer = || match self.undo_of()?.way {
            Way::Held {
                due, waits: false, ..
            } => Some(due),
            _ => None,
        };
        let due = match self.undo_todo() {
            Some((_, due)) => Some(due),
            None => answer(),
        };
        due.map_or_else(String::new, |due| {
            let left = due.saturating_duration_since(now).min(HOLD);
            format!(" · {}s", left.as_millis().div_ceil(1000))
        })
    }

    /// `u`: the newest held answer back at its questions or the newest held dismissal back on its
    /// line, else the last `x`, else undo a sent reply.
    pub(super) fn page_undo(&mut self, now: Instant) -> Action {
        if let Some(t) = self.undo_todo().map(|(t, _)| t.clone()) {
            self.take_flag_back(&t.session_id, &t.flag);
            self.page_land(Some(Sel::Todo(t.n)), None);
            return Action::None;
        }
        if self.assistant_holding() {
            if let Some(a) = self.assistant_take_back() {
                let id = a.item.id;
                let sel = if id < 0 {
                    self.session_sel(&a.item.session_id)
                } else {
                    Sel::Item(id)
                };
                // Every answer at its question, as it was. Before the cursor is there: what came back
                // earlier, which these were made from, is not to be taken up beside them.
                match a.words.fill {
                    Some(f) => self.dialog_back(*f, false),
                    None => self.assistant.put_back(id, a.words.reply),
                }
                self.page_land(Some(sel), None);
                self.asks_fit();
                self.reply_fit(now);
            }
            return Action::None;
        }
        if let Some(id) = self.assistant.page.as_mut().and_then(|p| p.last_x.pop()) {
            self.assistant.off.remove(&id);
            if let Some(p) = self.assistant.page.as_mut() {
                p.off.remove(&id);
            }
            return Action::AssistantBringBack(id);
        }
        if self.page_guarded(now) {
            return Action::None;
        }
        match self.card_command('u', now) {
            Some(a) => a,
            None => {
                self.set_status("nothing to take back", false, now);
                Action::None
            }
        }
    }

    /// `x`, or agreeing to take it off: the item leaves the list and the cursor goes on.
    pub(super) fn page_off(&mut self, id: i64, now: Instant) -> Action {
        self.help = false;
        let stops = self.page_stops();
        self.assistant.off.insert(id, self.assistant.asked);
        self.assistant.forget(id);
        let decision = self.assistant.page_has(id);
        if let Some(p) = self.assistant.page.as_mut() {
            p.off.insert(id);
            p.last_x.push(id);
        }
        if decision {
            self.page_advance(Some(id), now);
        } else {
            // A row of a section: the one after it, else the one before.
            let left = self.page_stops();
            let at = stops.iter().position(|s| *s == Sel::Item(id)).unwrap_or(0);
            let next = stops[at..]
                .iter()
                .chain(stops[..at].iter().rev())
                .find(|s| left.contains(s))
                .cloned();
            self.page_land(next, Some(now));
            self.page_moved_on(now);
        }
        Action::AssistantDismiss(id)
    }

    /// `tab`, on the page and on the card: take up answers that came back, else agree with what the
    /// open decision recommends. Never sends.
    pub(super) fn page_agree(&mut self, now: Instant) -> Action {
        if self.todo_here_open() {
            self.set_status(NO_ANSWER, false, now);
            return Action::None;
        }
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return Action::None;
        };
        if self.page_dropped(true, now) {
            return Action::None;
        }
        if self.take_up(id, now) {
            self.part_in_sight();
            return Action::None;
        }
        let offers = self.card_brief().is_some_and(|(_, b)| b.offers());
        match self.page_stand(id) {
            Stand::Open | Stand::Theirs => {}
            Stand::Returned if offers || self.page_can_agree() => {}
            _ => return Action::None,
        }
        // What isn't a reply is done at once.
        let acts = self.card_brief().is_some_and(|(_, b)| {
            !matches!(
                b.rec,
                Rec::Say(_) | Rec::NoLean(_) | Rec::Parts | Rec::Ask(_)
            )
        });
        if acts && self.page_guarded(now) {
            return Action::None;
        }
        let action = self.card_agree(now);
        // A `tab` that itself moved the cursor on: held down, it must not agree to the next.
        if self.assistant.card.as_ref().map(|c| c.id) != Some(id) {
            if let Some(p) = self.assistant.page.as_mut() {
                p.quiet_tab = now + OWN_MOVE_FOR;
            }
        }
        action
    }

    /// What `enter` does where the cursor is.
    fn enter_does(&self) -> Enter {
        let st = &self.assistant;
        let Some(id) = st.here() else {
            return Enter::Empty;
        };
        let Some(r) = st.replies.get(&id).filter(|r| !r.rests()) else {
            return Enter::Empty;
        };
        let takes = match self.page_stand(id) {
            _ if id < 0 => self.session_can_say(),
            Stand::Answered(a) => a.way.there(),
            Stand::Queued => true,
            Stand::Returned if st.returned.get(&id).is_some_and(|r| r.more) => true,
            Stand::Off => false,
            _ => st.card_item().is_some_and(|i| i.resolution.is_none()),
        };
        let writing = st.says_at(id);
        let given = r.marked().is_some_and(Given::any);
        let typed = r.marked().is_some_and(|g| g.typed().is_some());
        if r.at_gone() || (!takes && (writing || r.answers() > 0)) {
            Enter::Gone
        } else if writing && !typed {
            // Also over a tick, which does not show while the field is open.
            Enter::Close
        } else if r.answers() == 0 {
            Enter::Empty
        } else if r.full() {
            Enter::Send
        } else if given {
            Enter::Next
        } else if r.has_typed() {
            Enter::Send
        } else {
            Enter::Left
        }
    }

    /// Whether `enter` would send what is given here.
    pub(super) fn enter_sends(&self) -> bool {
        self.enter_does() == Enter::Send
    }

    /// `enter`, on the page and on the card: send what is given, held for a few seconds first. One
    /// the server refused asks "Send anyway?" before that. With nothing left and nothing held it
    /// goes to the next project. With nothing given it does nothing.
    pub(super) fn page_send(&mut self, now: Instant) -> Action {
        if self.enter_too_soon(now) || self.page_dropped(false, now) {
            return Action::None;
        }
        match self.enter_does() {
            Enter::Empty => self.page_nothing(now),
            Enter::Gone => {
                let why = match self.assistant.reply().is_some_and(Reply::at_gone) {
                    true => "that question is gone, nothing sent: esc keeps the words, ctrl+c clears them",
                    false => "no longer open, nothing sent: o opens the session, ctrl+c clears the words",
                };
                self.set_status(why, true, now);
            }
            Enter::Close => {
                self.assistant.stop_writing();
                let why = match self.assistant.reply().is_some_and(Reply::has_picks) {
                    true => "nothing written: what you ticked is back, press again",
                    false => "nothing written there: press again",
                };
                self.assistant.pause(now, why);
            }
            Enter::Next => {
                self.assistant.stop_writing();
                let r = (self.assistant.here()).and_then(|id| self.assistant.replies.get_mut(&id));
                if let Some(r) = r {
                    r.go_on();
                }
                self.assistant
                    .pause(now, "the next question: press again to go on");
                self.part_in_sight();
            }
            Enter::Left => {
                let left = self.assistant.reply().map_or(0, |r| r.left().len());
                let s = if left == 1 { "" } else { "s" };
                self.set_status(format!("{left} question{s} left to answer"), false, now);
            }
            Enter::Send => self.page_give(now),
        }
        Action::None
    }

    /// `enter` with nothing given: the next project where this one is done, else what does give.
    fn page_nothing(&mut self, now: Instant) {
        if self.todo_here_open() {
            self.set_status(NO_ANSWER, false, now);
            return;
        }
        if self.page_open_ids().is_empty() && !self.assistant.card_open() {
            // Leaving sends what is held at once: `enter` never does that.
            if self.assistant_holding() || self.page_guarded(now) {
                return;
            }
            if let Some(k) = self.page_key_of().and_then(|k| self.home_next(&k)) {
                self.close_page();
                self.open_page(k, now);
            }
            return;
        }
        let mut say: Vec<String> = Vec::new();
        let back = |id| self.assistant.waiting(id).is_some();
        if let Some(id) = self.assistant.here().filter(|id| *id > 0 && back(*id)) {
            say.push(self.take_up_key(id));
        } else if self.page_can_agree() {
            say.push("tab agrees".into());
        }
        say.extend(self.page_pick_keys().map(|p| format!("{p} picks")));
        if self.page_can_write() {
            say.push("space writes".into());
        }
        self.set_status(say.join(" · "), false, now);
    }

    /// Send what is given here: held, or for one the server refused after "Send anyway?", which is
    /// asked on the page.
    fn page_give(&mut self, now: Instant) {
        let st = &self.assistant;
        let Some(id) = st.here() else {
            return;
        };
        if !self.gate(now) {
            return;
        }
        let st = &self.assistant;
        let returned = st.returned.get(&id);
        // To a session, or more words for one already answered.
        let more = id < 0 || st.taken(id) || returned.is_some_and(|r| r.more);
        let asking = st.reply().is_some_and(|r| r.asking().is_some());
        let item = match st.card_item().filter(|_| !more) {
            Some(i) => Some(i),
            None => self.say_item_of(id).cloned(),
        };
        let Some(item) = item else {
            return;
        };
        // Asking the session decides nothing: there is nothing to send past the refusal.
        let Some(refused) = returned.filter(|r| r.force && !asking) else {
            self.page_hold(item, None, now);
            return;
        };
        let confirm = Confirm {
            id,
            label: item.name.clone(),
            text: st.reply_text(),
            reason: refused.reason.clone(),
        };
        let st = &mut self.assistant;
        st.stop_writing();
        st.confirm = Some(confirm);
        if let Some(c) = st.card.as_mut() {
            c.full = false;
        }
        self.page_follow();
    }

    /// Hold the answers to `item`, and go on. `past`: the y/n that sends them past a refusal.
    pub(super) fn page_hold(&mut self, item: AItem, past: Option<&Confirm>, now: Instant) {
        let id = item.id;
        self.assistant.stop_writing();
        // Its row says what it does.
        let asks = self.send_asks();
        let anyway = past.and_then(|c| self.anyway_held(c, asks.as_ref()));
        let force = past.is_some();
        if let Some(r) = self.assistant.replies.get_mut(&id) {
            r.asks = asks;
        }
        let Some(mut words) = self.reply_words(id) else {
            return;
        };
        words.anyway = anyway;
        words.past = past.map(|c| self.open_question(c));
        if id < 0 {
            // The session's row says it, and the cursor stays there.
            self.assistant_give(item, words, force, now);
            self.assistant.pause(now, "held: press again");
            return;
        }
        self.page_held(item, words, force, now);
    }

    /// `words` to decision `item` are held, and the cursor goes on.
    pub(super) fn page_held(&mut self, item: AItem, words: Words, force: bool, now: Instant) {
        let id = item.id;
        self.assistant.stop_writing();
        if let Some(p) = self.assistant.page.as_mut() {
            // An answered row of a section keeps its line among the decisions.
            if !p.order.contains(&id) {
                p.order.push(id);
            }
            p.items.insert(id, item.clone());
        }
        self.assistant_give(item, words, force, now);
        self.page_advance(Some(id), now);
    }

    // -- what the footer says --

    fn page_can_agree(&self) -> bool {
        let st = &self.assistant;
        let Some((id, (i, b))) = st.here().zip(self.card_brief()) else {
            return false;
        };
        let open = match self.page_stand(id) {
            Stand::Open | Stand::Theirs => true,
            Stand::Returned => {
                i.resolution.is_none() && st.returned.get(&id).is_some_and(|r| !r.more)
            }
            _ => false,
        };
        let at = match self.part_marked() {
            // One tick for all of it.
            Some(_) if b.offers() => st.answers().is_none().then_some(0),
            Some((at, _)) => at,
            None => st.answers().is_none().then_some(0),
        };
        open && st.waiting(id).is_none() && at.is_some_and(|at| b.acts(at))
    }

    /// `1-3`, when numbers pick an answer here.
    pub(super) fn page_pick_keys(&self) -> Option<String> {
        let id = self.assistant.card.as_ref()?.id;
        if !matches!(self.page_stand(id), Stand::Open | Stand::Returned) {
            return None;
        }
        let (i, b) = self.card_brief()?;
        if matches!(b.rec, Rec::Parts) {
            let at = self.shown_of(&i, &b).reply.at?;
            return Some(format!("1-{}", b.parts.get(at)?.options.len()));
        }
        let open = self.assistant_open_of(&i);
        match self
            .assistant
            .card_picks(&i, open.as_ref(), Some(&b))
            .0
            .len()
        {
            0 => None,
            1 => Some("1".into()),
            n => Some(format!("1-{n}")),
        }
    }

    /// What `enter` does with nothing left and nothing held: the next project that needs the owner.
    fn page_next(&self) -> Option<String> {
        if !self.page_open_ids().is_empty() || self.assistant_holding() {
            return None;
        }
        let k = self.home_next(&self.page_key_of()?)?;
        Some(format!("enter next project: {}", project_name(&k.1)))
    }

    /// The page's footer: its keys, the least needed left out where they don't all fit.
    pub(super) fn page_footer(&self, width: usize, now: Instant) -> String {
        let st = &self.assistant;
        let wide = width >= WIDE;
        let Some(p) = &st.page else {
            return String::new();
        };
        // (the key, how soon it goes when there is no room: 0 stays)
        let mut keys: Vec<(String, u8)> = Vec::new();
        let mut add = |k: &str, drop: u8| keys.push((k.to_owned(), drop));
        let holding = self.page_holding();
        let lost = self.lost_here().is_some();
        let takes = self.lost_to_take().is_some();
        let queued = (st.here()).is_some_and(|id| !lost && st.note_shows(id));
        // With something given `enter` is about that.
        let does = self.enter_does();
        let next = self.page_next();
        let next = next.filter(|_| does == Enter::Empty && !self.todo_here_open());
        // A dialog has its own keys under it, and `←` `→` switch its tabs first.
        let fill = self.dialog_here().map(|(_, f)| f);
        let dialog = fill.is_some();
        let turns = |by: isize| fill.as_ref().is_some_and(|f| f.beside(by).is_some());
        if let Some(n) = &next {
            add(n, 0);
        }
        match &p.cursor {
            Some(Sel::Item(id)) => {
                let stand = self.page_stand(*id);
                let live = matches!(stand, Stand::Open | Stand::Returned | Stand::Theirs);
                let given = st.reply().is_some();
                if live {
                    for (k, d) in self.giving_keys(wide) {
                        add(&k, d);
                    }
                } else if given {
                    if does == Enter::Send {
                        add(&format!("enter send to {}", self.say_name(*id)), 0);
                        add("space edit", 1);
                    }
                    add("ctrl+c clear", 0);
                } else if st.waiting(*id).is_some() {
                    add(&self.take_up_key(*id), 0);
                }
                if live {
                    // Once something is given, what answers and sends it stays longest.
                    let (pr, card) = if given { (4, 5) } else { (3, 2) };
                    if self.looks_here() {
                        add("v look", if given || dialog { 4 } else { 1 });
                    }
                    if let Some((i, b)) = self.card_brief() {
                        if let Some(p) = self.page_pr(&i, &b).filter(|_| !dialog) {
                            if wide {
                                add(&format!("b PR #{}", p.number), pr);
                            } else {
                                add("b PR", pr);
                            }
                        }
                        if reviewable(&i) {
                            if sent_and_open(&i) {
                                add("u undo", 4);
                            } else {
                                add("k right", 4);
                            }
                            add("w wrong", 4);
                        }
                    }
                    if !turns(1) {
                        add("→ card", card);
                    }
                } else if self.page_can_write() && !given {
                    add("↑↓ move", 1);
                    add("space say more", 0);
                }
                if wide || !live {
                    // On its line where the session answered.
                    let answered =
                        |b: &Brief| (b.owed.as_ref()).is_some_and(|o| o.stage == Stage::Answered);
                    if !live || !self.card_brief().is_some_and(|(_, b)| answered(&b)) {
                        add("o session", if given { 6 } else { 4 });
                    }
                }
                if holding {
                    add(TAKE, 0);
                }
                if live && wide && !given && !matches!(stand, Stand::Theirs) {
                    add("x off the list", 5);
                }
            }
            Some(Sel::Section(Section::Older)) => {
                add("→ show them", 0);
                add("↑↓ move", 1);
            }
            Some(Sel::Section(_)) => {
                add("→ show / hide", 0);
                add("↑↓ move", 1);
                if !p.project.is_empty() {
                    add("l level", 2);
                    add("c care", 3);
                }
            }
            Some(Sel::Session(_) | Sel::Todo(_)) => {
                if self.todo_here_open() && !lost {
                    add("x dismiss", 0);
                }
                match st.here().filter(|_| st.reply().is_some()) {
                    Some(id) => {
                        add(&format!("enter send to {}", self.say_name(id)), 0);
                        add("space edit", 1);
                        add("ctrl+c clear", 0);
                    }
                    None if self.page_can_write() => add("space write", 0),
                    None => {}
                }
                add("→ session", 0);
                add("↑↓ move", 1);
                add("L level", 2);
                if p.project.is_empty() {
                    add("c care", 3);
                }
            }
            _ => add("↑↓ move", 0),
        }
        if queued && !self.todo_here_open() {
            add("x hide", 4);
        }
        if lost {
            add("x clear the queued words", 0);
        }
        if holding && !matches!(p.cursor, Some(Sel::Item(_))) {
            add(TAKE, 0);
        }
        if !turns(-1) {
            add("← back", 0);
        }
        add(if wide { "? keys" } else { "?" }, 0);
        if lost {
            keys.retain(|(k, _)| k != "x off the list");
        }
        if takes {
            // In the place of what `space` does without them.
            let at = keys.iter().position(|(k, _)| k.starts_with("space "));
            keys.retain(|(k, _)| !k.starts_with("space "));
            keys.insert(at.unwrap_or(0), (TAKES.to_owned(), 0));
        }
        self.fit_undo(keys, width.saturating_sub(3), now)
    }

    /// Who the owner's words for `id` go to, in a footer.
    fn say_name(&self, id: i64) -> String {
        let name = self.page_item(id).map(|i| one_line(&i.name));
        let name = name.filter(|n| !n.is_empty());
        clip(&name.unwrap_or_else(|| "the session".into()), 32)
    }

    /// `tab` where answers wait to be taken up.
    fn take_up_key(&self, id: i64) -> String {
        let asks = self
            .assistant
            .waiting(id)
            .is_some_and(|r| r.asking().is_some());
        let key = if asks {
            "tab ask first"
        } else {
            "tab your answers again"
        };
        key.to_owned()
    }

    /// The keys that give and send the open decision's answers, for the page's footer and the
    /// card's: what `enter` does now comes first.
    pub(super) fn giving_keys(&self, wide: bool) -> Vec<(String, u8)> {
        let st = &self.assistant;
        let mut out: Vec<(String, u8)> = Vec::new();
        let Some(id) = st.here().filter(|_| self.dialog_here().is_none()) else {
            return out;
        };
        let mut add = |k: String, drop: u8| out.push((k, drop));
        if st.waiting(id).is_some() {
            add(self.take_up_key(id), 0);
            return out;
        }
        let back = st.returned.contains_key(&id);
        let r = st.reply();
        match self.enter_does() {
            Enter::Next => add("enter next question".into(), 0),
            Enter::Send => add(self.sends_as(), 0),
            _ => {}
        }
        // `esc` never clears a word of the owner's.
        let clear = match r {
            Some(r) if !back && r.has_picks() && r.has_words() => "esc clear ticks",
            Some(r) if !back && r.has_picks() => "esc clear",
            _ => "ctrl+c clear",
        };
        let marked = self.part_marked();
        let picks = self.page_pick_keys();
        if let Some((None, _)) = marked {
            let what = if wide { "change an answer" } else { "change" };
            add(format!("backspace {what}"), 0);
            add(clear.into(), 0);
            return out;
        }
        let several = marked.is_some();
        let at = marked.and_then(|(at, _)| at).unwrap_or(0);
        if r.is_some_and(|r| r.typed(at).is_some()) {
            add("space edit".into(), 1);
        } else {
            let given = r.is_some_and(|r| r.given(at));
            if let Some(p) = picks {
                match (given, several && wide) {
                    (true, _) => add(format!("{p} pick another"), 0),
                    (_, false) if r.is_some_and(|r| r.asking().is_some()) => {
                        add(format!("{p} pick instead"), 0);
                    }
                    (_, true) => add(format!("{p} answer question {}", at + 1), 0),
                    _ => add(format!("{p} pick"), 0),
                }
            }
            add("space write".into(), 1);
        }
        if at > 0 {
            add(format!("backspace question {at}"), 3);
        }
        if r.is_some() {
            add(clear.into(), 2);
        }
        out
    }

    /// What `enter` says where it sends.
    fn sends_as(&self) -> String {
        let st = &self.assistant;
        let left = st.reply().map(Reply::left).unwrap_or_default();
        let back = st.here().is_some_and(|id| st.returned.contains_key(&id));
        match left[..] {
            _ if st.reply().is_some_and(|r| r.asking().is_some()) => "enter ask".into(),
            [] if back => "enter send again".into(),
            [] => "enter send".into(),
            [n] => format!("enter send without question {}", n + 1),
            _ => format!("enter send without {} questions", left.len()),
        }
    }

    /// The footer while words are typed: every other key is text.
    pub(super) fn writing_footer(&self, width: usize) -> String {
        let st = &self.assistant;
        let Some(id) = st.here() else {
            return String::new();
        };
        let to_session = id < 0 || st.taken(id) || st.returned.get(&id).is_some_and(|r| r.more);
        let does = self.enter_does();
        let mut keys: Vec<(String, u8)> = Vec::new();
        match does {
            Enter::Close => keys.push(("enter/esc stop writing".into(), 0)),
            Enter::Next => keys.push(("enter next question".into(), 0)),
            Enter::Send if to_session => {
                keys.push((format!("enter send to {}", self.say_name(id)), 0));
            }
            Enter::Send => keys.push((self.sends_as(), 0)),
            _ => {}
        }
        keys.push(("shift+enter new line".into(), 1));
        if self.takes_images(id) {
            keys.push(("ctrl+v image".into(), 3));
        }
        if self.lists_files() {
            keys.push(("@ file".into(), 4));
        }
        if does != Enter::Close {
            keys.push(("esc stop writing".into(), 0));
            keys.push(("ctrl+c clear".into(), 0));
        }
        fit_keys(keys, width.saturating_sub(3))
    }

    /// The card's footer: the keys that answer, then its own.
    pub(super) fn card_footer(&self, width: usize, now: Instant) -> String {
        let wide = width >= WIDE;
        let given = self.assistant.reply().is_some();
        let mut keys: Vec<(String, u8)> = Vec::new();
        if let Some(i) = self.assistant.card_item() {
            let open = self.assistant_open_of(&i);
            let mut add = |k: &str, drop: u8| keys.push((k.to_owned(), drop));
            if self.looks_here() {
                add("v look", if given { 4 } else { 1 });
            }
            let take = if self.assistant.driving.contains(&i.session_id) {
                "t hand back"
            } else {
                "t take over"
            };
            if sent_and_open(&i) {
                if !given {
                    add("tab keep", 0);
                }
                if !self.page_holding() {
                    add("u undo", 0);
                }
                add("w wrong", 0);
            } else if i.stall == "permission" && !given {
                // Allowed or denied in the session: opening it leads.
                add("tab open", 0);
                add("space write", 0);
            }
            let answers = !(keys.iter().any(|(k, _)| k == "tab open"));
            if answers {
                let own = self.giving_keys(wide);
                let review = sent_and_open(&i) && !given;
                keys.extend(
                    own.into_iter()
                        .filter(|(k, _)| !review || k.starts_with("space")),
                );
            }
            let mut add = |k: &str, drop: u8| keys.push((k.to_owned(), drop));
            if !given && open.is_some_and(|o| o.url().is_some()) && !sent_and_open(&i) {
                add("b open PR", 3);
            }
            if answers {
                add("→ open", if given { 4 } else { 0 });
            }
            add(take, 5);
            let watched = self.assistant_level_of(&i) == Level::Watch && !i.project.is_empty();
            if watched && answers && !given && !sent_and_open(&i) {
                // The level line points here: raising the project gets the judge's brief.
                add("l level", 3);
            }
            if !sent_and_open(&i) {
                if reviewable(&i) {
                    add("k right", 4);
                    add("w wrong", 4);
                }
                if !SENT_KINDS.contains(&i.kind.as_str()) && !given {
                    add("x off the list", 4);
                }
            }
        }
        if self.page_holding() {
            keys.push((TAKE.into(), 0));
        }
        keys.push(("← back".into(), 0));
        keys.push((if wide { "? keys" } else { "?" }.into(), 0));
        self.fit_undo(keys, width.saturating_sub(3), now)
    }

    // -- the screen --

    /// The page in `height` lines (its left part on a wide screen).
    pub(super) fn assistant_page(
        &self,
        width: usize,
        height: usize,
        now_ms: u64,
        now: Instant,
    ) -> Drawn {
        let _still = once::still();
        let beside = width >= SIDE_FROM;
        let width = page_width(width);
        let mut d = Drawn::default();
        let Some(p) = &self.assistant.page else {
            return d;
        };
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let grey = Style::new().fg(GREY);
        let mark = |t: String| ends(Vec::new(), vec![Span::styled(t, grey)], edge);
        let all = self.assistant_has();
        let none = Has::default();
        let h = all
            .get(&(p.profile.clone(), p.project.clone()))
            .unwrap_or(&none);

        let asked = self.assistant.confirming();
        // As much as fits; past that it scrolls.
        let mut blocks = Vec::new();
        let mut scrolls = None;
        let given = self.assistant.reply().is_some();
        // Beside the page all of what it said has a place of its own.
        let dialog = (self.dialog_here().map(|(i, _)| i)).or_else(|| self.past_here());
        let dialog = dialog.map(|i| match height {
            _ if !super::dialog::is_job(&i) => (ALL, 0),
            _ if beside => (0, 0),
            TALL.. => (4, self.least_said(&i, height)),
            _ => (2, self.least_said(&i, height)),
        });
        for room in rooms(!wide, height < SHORT, given, dialog) {
            d = Drawn::default();
            self.page_head(&mut d, h, width, (room.form(), room.standing), now_ms);
            // Where the page scrolls anyway, they leave the decisions more of it.
            let tight = !room.around && room.one_line && room.standing == 0;
            let at = (width, height, tight);
            let listed = self.page_todos(&mut d, at, room.form(), now_ms, now);
            self.decisions_head(&mut d, width, room.form(), listed);
            blocks = self.page_blocks(width, room, now_ms, now);
            let tall: usize = blocks
                .iter()
                .enumerate()
                .map(|(n, b)| b.out.len() + usize::from(b.gap && n > 0))
                .sum();
            // The answers on the line are read against the facts: the decisions around the open
            // one go before those.
            // While y/n is asked, its facts go before a line of what goes out.
            let read = given && !asked;
            let more = |r: &(Room, Drawn)| read && r.0.open.facts != room.open.facts;
            if scrolls.as_ref().is_some_and(more) {
                break;
            }
            // The question, what follows it and then what it is about have the rows that are left.
            let grown = |left: usize| {
                let of = |b: &[Block]| b.iter().map(|b| b.out.len()).sum::<usize>();
                let (has, about) = (
                    of(&blocks),
                    blocks.iter().map(|b| b.out.about).sum::<usize>(),
                );
                let mut ways = [room; 3];
                ways[0].open.ask = room.open.ask.saturating_add(left);
                ways[1].open.after = room.open.after.saturating_add(left);
                if matches!(dialog, Some((ALL, _))) && room.open.said < ALL {
                    ways[2].open.said = about + left;
                }
                let more = ways.into_iter().filter(|r| left > 0 && *r != room);
                let mut more = more.filter(|r| {
                    let rows = of(&self.page_blocks(width, *r, now_ms, now));
                    rows > has && rows <= has + left
                });
                more.next().unwrap_or(room)
            };
            if d.out.len() + tall <= height {
                let more = grown(height - d.out.len() - tall);
                if more != room {
                    blocks = self.page_blocks(width, more, now_ms, now);
                }
                for (n, b) in blocks.into_iter().enumerate() {
                    if b.gap && n > 0 {
                        d.line(Line::raw(""), None);
                    }
                    d.block(b.out, b.sel.as_ref());
                }
                return d;
            }
            // Giving up more of the open decision helps nothing where the page scrolls anyway:
            // it is drawn with the most of it that fits a screen.
            let settled =
                room.standing == 0 && !room.around && (!room.head || (wide && height >= SHORT));
            let open = (blocks.iter()).position(|b| b.sel.is_some() && b.sel == p.cursor);
            // A row for what is below, and one for what is above.
            let used = |at: usize| d.out.len() + blocks[at].out.len() + 1 + usize::from(at > 0);
            if settled && open.is_none_or(|at| used(at) <= height) {
                let left = open.map_or(0, |at| height - used(at));
                scrolls.get_or_insert((grown(left), d));
                // A dialog has the room: the others are counted.
                if dialog.is_some() {
                    break;
                }
            }
        }
        if let Some((room, head)) = scrolls {
            blocks = self.page_blocks(width, room, now_ms, now);
            d = head;
        } else {
            d = Drawn::default();
            let last = rooms(!wide, height < SHORT, given, dialog)
                .pop()
                .map_or(2, |r| r.form());
            self.page_head(&mut d, h, width, (last, 0), now_ms);
            let listed = self.page_todos(&mut d, (width, height, true), last, now_ms, now);
            self.decisions_head(&mut d, width, last, listed);
        }
        if blocks.is_empty() {
            // To-dos alone, and no room for all that is above them.
            return d;
        }
        // Whole decisions around the cursor, a row for what is below and one for what is above,
        // when there is any.
        let mut room = height.saturating_sub(d.out.len() + 1).max(1);
        let at = blocks
            .iter()
            .position(|b| b.sel.is_some() && b.sel == p.cursor)
            .unwrap_or(0);
        // At a reply that is longer than the screen the decision's title stays above it, and
        // under it what is ticked further on, what sending it does and the y/n.
        let (mut title, mut pinned) = (None, CardLines::default());
        if let Some(b) = blocks.get_mut(at).filter(|b| b.out.len() >= room) {
            (title, pinned) = b.out.unpin(room);
            let taken = pinned.len() + title.as_ref().map_or(0, CardLines::len);
            room = room.saturating_sub(taken).max(1);
        }
        let tall = |b: &[Block]| b.iter().map(|b| b.out.len()).sum::<usize>();
        let less = room.saturating_sub(1).max(1);
        let long = blocks.get(at).map_or(0, |b| b.out.len());
        // What goes out is to be read: from its first line, and how much of it is cut.
        let read = pinned.len() > 0 && !self.assistant.writing();
        // Not scrolled by the owner: what the keys act on is in sight.
        let keep = blocks.get(at).and_then(|b| b.out.in_sight(less));
        let wanted = match (p.scroll, keep) {
            (Some(scroll), _) => scroll,
            (None, Some((from, end))) if read => from.min(end.saturating_sub(less)),
            (None, Some((_, end))) if end > less => end - less,
            _ => 0,
        };
        let top = tall(&blocks[..=at]) <= room || (at == 0 && wanted == 0);
        let room = if top { room } else { less };
        let mut from = 0;
        while from < at && tall(&blocks[from..=at]) > room {
            from += 1;
        }
        let mut to = at + 1;
        while to < blocks.len() && tall(&blocks[from..=to]) <= room {
            to += 1;
        }
        let count = |b: &[Block]| {
            b.iter()
                .filter(|b| matches!(b.sel, Some(Sel::Item(_))))
                .count()
        };
        let over = if long > room {
            long.saturating_sub(less)
        } else {
            0
        };
        let scroll = wanted.min(over);
        d.at = scroll;
        d.step = less.saturating_sub(1).max(1);
        let above = count(&blocks[..from]);
        let cut = match keep {
            _ if pinned.len() == 0 => 0,
            Some((from, _)) if read => scroll.saturating_sub(from),
            _ => scroll,
        };
        let s = if cut == 1 { "" } else { "s" };
        // What its session said has no row here.
        let all = if dialog.is_some() {
            "→ all of it · "
        } else {
            ""
        };
        if cut > 0 {
            if let Some(t) = title.take() {
                d.block(t, p.cursor.as_ref());
            }
            d.line(mark(format!("{all}↑ {cut} line{s}")), None);
        } else if above > 0 {
            d.line(mark(format!("↑ {above} above")), None);
        } else if scroll > 0 {
            d.line(mark(format!("{all}↑ more")), None);
        }
        if let Some(t) = title {
            d.block(t, p.cursor.as_ref());
        }
        let below = count(&blocks[to..]);
        let more = to < blocks.len();
        let mut steps = 0;
        if let Some(b) = blocks.get_mut(at).filter(|_| over > 0) {
            let on = b.out.page_on(scroll, scroll + room);
            d.step = d.step.min(on);
            // The last screen of it ends where it does.
            let end = match scroll < over {
                true => b.out.cut_steps(scroll, scroll + room),
                false => scroll + room,
            };
            steps = b.out.steps.iter().filter(|l| **l >= end).count();
        }
        for mut b in blocks.drain(from..to) {
            if over > 0 {
                b.out.lines = b.out.lines.into_iter().skip(scroll).take(room).collect();
                b.out.links.retain_mut(|l| {
                    let keep = l.line >= scroll && l.line < scroll + room;
                    l.line = l.line.saturating_sub(scroll);
                    keep
                });
                b.out.cursor = (b.out.cursor)
                    .filter(|(line, _)| (scroll..scroll + room).contains(line))
                    .map(|(line, col)| (line - scroll, col));
            }
            d.block(b.out, b.sel.as_ref());
        }
        d.over = over;
        if pinned.len() > 0 {
            let left = over - scroll;
            if steps > 0 {
                d.line(mark(steps_more(steps)), None);
            } else if left > 0 {
                let s = if left == 1 { "" } else { "s" };
                d.line(mark(format!("↓ {left} more line{s}")), None);
            }
            d.block(pinned, None);
        } else if below > 0 {
            d.line(mark(format!("↓ {below} below")), None);
        } else if more || scroll < over {
            d.line(mark("↓ more".into()), None);
        }
        d
    }

    /// The title and the facts (or the first `lines` of where the project stands).
    fn page_head(
        &self,
        d: &mut Drawn,
        h: &Has,
        width: usize,
        (form, lines): (u8, usize),
        now_ms: u64,
    ) {
        let Some(p) = &self.assistant.page else {
            return;
        };
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let open = self.page_open_ids();
        let asked = self.page_asked_ids().len();
        let out = (p.order.iter())
            .filter(|id| matches!(self.page_stand(**id), Stand::Answered(_) | Stand::Queued))
            .count();
        // An ask that is held or on its way is off the list, but no answer.
        let answered = (p.order.iter())
            .filter(|id| match self.page_stand(**id) {
                Stand::Answered(a) => a.words.reply.asking().is_none(),
                Stand::Queued => true,
                _ => false,
            })
            .count();
        let name = project_name(&p.project);
        let mut left = Vec::new();
        let sep = || Span::styled(" · ", grey);
        let leaves = open.iter().filter_map(|id| self.assistant.listed(*id));
        let leaves = leaves.filter(|i| self.assistant_leaves(i)).count();
        let needs = open.len() - leaves;
        let todos = self.todos_open().count();
        // Words that were queued and don't go need the owner too.
        let lost = self.page_lost();
        if needs == 0 && lost > 0 {
            // Said below.
        } else if needs > 0 {
            let mut n = if !wide && out > 0 {
                needs.to_string()
            } else {
                decisions(needs)
            };
            if out > 0 {
                n.push_str(" left");
            }
            left.extend([sep(), Span::styled(n, amber)]);
        } else if todos == 0 {
            let t = if out > 0 {
                "nothing left"
            } else {
                "nothing needs you"
            };
            left.push(Span::styled(format!(" · {t}"), grey));
        }
        if todos > 0 {
            left.extend([sep(), Span::styled(wanted(0, todos, ""), amber)]);
        }
        if answered > 0 {
            left.push(Span::styled(format!(" · {answered} answered"), grey));
        } else if out == 0 {
            let (ready, guesses) = self.assistant_answers(
                open.iter().filter_map(|id| self.assistant.listed(*id)),
                now_ms,
            );
            let mut say = |n: usize, one: &str, many: &str| {
                if n > 0 {
                    let t = if n == 1 { one } else { many };
                    left.push(Span::styled(format!(" · {n} {t}"), grey));
                }
            };
            if wide {
                say(ready, "answer ready", "answers ready");
            } else {
                say(ready, "ready", "ready");
            }
            say(guesses, "guess", "guesses");
        }
        if leaves > 0 {
            left.push(Span::styled(format!(" · {leaves} to leave"), grey));
        }
        if asked > 0 {
            left.push(Span::styled(format!(" · {asked} asked"), grey));
        }
        let new = open.iter().filter(|id| p.came.contains(id)).count();
        if new > 0 {
            left.push(Span::styled(format!(" · {new} new"), grey));
        }
        let back = p
            .order
            .iter()
            .filter(|id| self.assistant.returned.contains_key(id))
            .count()
            + lost;
        if back > 0 {
            let returned = |id: &&i64| {
                let r = self.assistant.returned.get(id);
                r.is_some_and(|r| r.unconfirmed)
            };
            let unsure = p.order.iter().filter(returned).count();
            let text = super::sends::did_not_go(back, unsure);
            left.extend([sep(), Span::styled(text, amber)]);
        }
        if self.assistant_paused() {
            left.extend([sep(), Span::styled("paused", amber)]);
        }
        let t = h.tally();
        let mut right: Vec<String> = Vec::new();
        if wide {
            let s = if t.total == 1 { "" } else { "s" };
            right.push(match (t.total, t.working) {
                (0, _) => "no sessions".into(),
                (n, 0) => format!("{n} session{s}, none working"),
                (n, w) => format!("{n} session{s}, {w} working"),
            });
        }
        right.extend(h.row.map(|r| self.assistant_level_word(r)));
        let oldest = open
            .iter()
            .filter_map(|id| self.assistant.listed(*id))
            .map(|i| i.created_at)
            .chain(self.todos_open().map(|t| t.flag.since))
            .min();
        if oldest.is_some() {
            right.push(format!("oldest {}", age(now_ms, oldest)));
        }
        let used: usize = left.iter().map(Span::width).sum();
        // The name comes first: what is on the right goes, a part at a time, before it is cut.
        let least = name.chars().count().min(NAME_LEAST) + 4;
        while !right.is_empty() && used + right.join(" · ").chars().count() + least > edge {
            right.remove(0);
        }
        let right = right.join(" · ");
        let room = edge.saturating_sub(used + right.chars().count() + 3).max(8);
        let mut title = vec![Span::styled(format!(" {}", clip(&name, room)), bold)];
        title.extend(left);
        d.line(ends(title, vec![Span::styled(right, grey)], edge), None);
        if form >= 2 {
            return;
        }
        d.line(
            Line::styled(
                format!(" {}", "─".repeat(edge.saturating_sub(1))),
                Style::new().fg(DARK_GREY),
            ),
            None,
        );
        let key = (p.profile.clone(), p.project.clone());
        // A narrow page has the facts: the sentence is on the first screen.
        let standing = self.standing_of(&key, h, now_ms).filter(|_| wide);
        match standing {
            // The rule above is room enough.
            Some(_) if lines == 0 => {}
            Some(s) => {
                for l in s.page_lines(edge, lines) {
                    d.line(l, None);
                }
                d.line(Line::raw(""), None);
            }
            None => {
                page_facts(d, h, edge);
                d.line(Line::raw(""), None);
            }
        }
    }

    /// The heading of the decisions; under a list of to-dos (`listed`) there is always one.
    fn decisions_head(&self, d: &mut Drawn, width: usize, form: u8, listed: bool) {
        let Some(p) = &self.assistant.page else {
            return;
        };
        if p.order.is_empty() || (form >= 2 && !listed) {
            return;
        }
        let grey = Style::new().fg(GREY);
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let settled = self.page_open_ids().is_empty() && self.page_lost() == 0;
        // An ask that is held or on its way is off the list, but no answer.
        let answered = p.order.iter().any(|id| match self.page_stand(*id) {
            Stand::Answered(a) => a.words.reply.asking().is_none(),
            Stand::Queued => true,
            _ => false,
        });
        let head = if settled && answered {
            " Answered just now".to_owned()
        } else if form == 0 {
            " Decisions".to_owned()
        } else {
            let at = match &p.cursor {
                Some(Sel::Item(id)) => p.order.iter().position(|x| x == id),
                _ => None,
            };
            match at {
                Some(at) => format!(" Decisions · {} of {}", at + 1, p.order.len()),
                None => format!(" Decisions · {}", p.order.len()),
            }
        };
        let head = if self.page_rereads(width, form) {
            format!("{head} · reading these again")
        } else {
            head
        };
        let open = self.assistant.card_item();
        // Nothing goes from one that is no longer open.
        let dialog =
            self.past_here().is_some() || open.is_some_and(|i| !self.dialog_of(&i).is_empty());
        let note = if (settled && !self.assistant_holding()) || !self.undo_works() || dialog {
            ""
        } else if wide {
            "enter sends · u undoes it within 5s"
        } else {
            "enter sends · u undoes it"
        };
        d.line(
            ends(
                vec![Span::styled(head, grey)],
                vec![Span::styled(note, grey)],
                edge,
            ),
            None,
        );
    }

    /// The to-dos, above the decisions: a line each, and under the cursor what goes on. They don't
    /// scroll with the decisions, so they take half the screen at most, and a quarter of a `tight`
    /// one while the cursor is further down: a single line where that is only a few rows. Whether they
    /// are a list.
    fn page_todos(
        &self,
        d: &mut Drawn,
        (width, height, tight): (usize, usize, bool),
        form: u8,
        now_ms: u64,
        now: Instant,
    ) -> bool {
        let Some(p) = self.assistant.page.as_ref().filter(|p| !p.todos.is_empty()) else {
            return false;
        };
        let grey = Style::new().fg(GREY);
        let on = p.todos.iter().any(|t| p.cursor == Some(Sel::Todo(t.n)));
        if tight && !on && height < ONE_TODO {
            let (line, sel) = self.todos_line(&p.todos, width);
            d.line(line, Some(sel));
            return false;
        }
        if height > 3 {
            d.line(Line::styled(" To do", grey), None);
        }
        let mut lines: Vec<CardLines> = (p.todos.iter())
            .map(|t| self.todo_lines(t, width, form < 2, now_ms, now))
            .collect();
        let at = p
            .todos
            .iter()
            .position(|t| p.cursor == Some(Sel::Todo(t.n)));
        let part = if tight && at.is_none() { 4 } else { 2 };
        let at = at.unwrap_or(0);
        let tall = |b: &[CardLines]| b.iter().map(CardLines::len).sum::<usize>();
        let most = (height / part).max(2);
        // The one under the cursor has the owner's words: it may take what is left of the screen, but
        // for the rows that say what else there is.
        let left = height.saturating_sub(d.out.len() + 2).max(1);
        if let Some(l) = lines.get_mut(at).filter(|l| l.len() > left) {
            l.shorten(left);
        }
        let (mut from, mut to) = (0, lines.len());
        if tall(&lines) > most {
            // A row says how many more there are.
            let room = most - 1;
            while from < at && tall(&lines[from..=at]) > room {
                from += 1;
            }
            to = at + 1;
            while to < lines.len() && tall(&lines[from..=to]) <= room {
                to += 1;
            }
        }
        let more = lines.len() - (to - from);
        for (t, l) in p.todos.iter().zip(lines).take(to).skip(from) {
            d.block(l, Some(&Sel::Todo(t.n)));
        }
        if more > 0 {
            d.line(Line::styled(format!("    {more} more"), grey), None);
        }
        if form == 0 {
            d.line(Line::raw(""), None);
        }
        true
    }

    /// All `todos` on one line, and the one it is the row of: the first that is not dismissed.
    fn todos_line(&self, todos: &[Todo], width: usize) -> (Line<'static>, Sel) {
        let grey = Style::new().fg(GREY);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let open = self.todos_open().next();
        let (t, style) = open.map_or((&todos[0], grey), |t| (t, bold));
        let more = match todos.len() - 1 {
            0 => String::new(),
            n => format!(" · {n} more"),
        };
        let lead = " To do  ";
        let room = width.saturating_sub(1 + lead.len() + more.chars().count());
        let line = Line::from(vec![
            Span::styled(lead, grey),
            Span::styled(clip(&plain(&t.flag.what), room), style),
            Span::styled(more, grey),
        ]);
        (line, Sel::Todo(t.n))
    }

    /// A to-do; `detail`: with what its session does under it, where the cursor is.
    fn todo_lines(
        &self,
        t: &Todo,
        width: usize,
        detail: bool,
        now_ms: u64,
        now: Instant,
    ) -> CardLines {
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let page = self.assistant.page.as_ref();
        let selected = page.is_some_and(|p| p.cursor == Some(Sel::Todo(t.n)));
        let s = self.assistant_session(&t.session_id);
        let held = self.flag_held(&t.session_id, &t.flag);
        let open = held.is_none() && t.sent.is_none();
        let right = match (t.sent, held) {
            (Some(at), _) => vec![Span::styled(format!("dismissed {}", clock(at)), grey)],
            (None, Some(due)) => {
                let said = format!("dismissed · {}", sends_in(due, now));
                let key = self.undo_key_of(width);
                // Where `esc` comes first only beside all of what it asks for.
                let all = plain(&t.flag.what).width() + said.width() + key.width() + 4 <= edge;
                let mut right = vec![Span::styled(said, grey)];
                if !key.is_empty() && (all || self.undo_works()) {
                    right.extend(undo_key(key));
                }
                right
            }
            (None, None) => {
                let name = clip(&one_line(&t.name), if wide { 32 } else { 20 });
                let when = age(now_ms, Some(t.flag.since));
                vec![Span::styled(format!("{name} · {when}"), grey)]
            }
        };
        let room = edge.saturating_sub(right.iter().map(Span::width).sum::<usize>() + 4);
        let working = open && s.is_some_and(|s| still_working(&s.info));
        let (what, tail) = fit_what("", &plain(&t.flag.what), working, room);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let left = vec![
            Span::styled(if selected { "❯ " } else { "  " }, lavender),
            // Bold is what waits for the owner.
            Span::styled(what, if open { bold } else { grey }),
            Span::styled(if tail { STILL_WORKING } else { "" }, grey),
        ];
        let mut out = CardLines::default();
        out.push(ends(left, right, edge));
        let mut fact = |label: &str, text: &str| {
            let text = clip(text, edge.saturating_sub(INDENT + LABEL));
            out.push(Line::from(vec![
                Span::raw(" ".repeat(INDENT)),
                Span::styled(pad(label, LABEL), grey),
                Span::styled(text, grey),
            ]));
        };
        if selected && open && detail {
            let doing = s.map(|s| plain(&summary(s))).unwrap_or_default();
            if !doing.is_empty() {
                fact("Going on", &doing);
            }
            if t.flag.source == FlagSource::Shell {
                fact("Read from", "a waiting script");
            }
        }
        // The owner's words to its session.
        let say = self.assistant.says.get(&t.session_id).copied();
        if let Some(say) = say.filter(|_| self.todo_has_words(t)) {
            let place = (INDENT, width, 0);
            let (mut said, _) = self.said_rows(Some(say), selected, place, Vec::new(), now);
            if let Some(first) = said.first_mut() {
                first.spans.insert(0, Span::raw(" ".repeat(INDENT)));
            }
            out.lines.extend(said);
            if selected {
                self.words_under(&mut out, say, edge);
            }
        }
        out
    }

    /// Whether every open decision is about to be read again, and the line over them says so.
    fn page_rereads(&self, width: usize, form: u8) -> bool {
        let open = self.page_open_ids();
        let mut all = open.iter().map(|id| self.assistant.listed(*id));
        let all = all.all(|i| i.is_some_and(|i| i.reread));
        width >= WIDE && form < 2 && !open.is_empty() && all
    }

    /// What is under the cursor, with the least around it.
    pub(super) fn block_here(&self, width: usize, now_ms: u64, now: Instant) -> CardLines {
        let width = page_width(width);
        let Some(fit) = rooms(width < WIDE, false, true, None).pop() else {
            return CardLines::default();
        };
        let here = self.assistant.page.as_ref().and_then(|p| p.cursor.as_ref());
        let blocks = self.page_blocks(width, fit, now_ms, now).into_iter();
        let mut at = blocks.filter(|b| b.sel.as_ref() == here && here.is_some());
        at.next().map(|b| b.out).unwrap_or_default()
    }

    /// The decisions, and the sections under them.
    fn page_blocks(&self, width: usize, fit: Room, now_ms: u64, now: Instant) -> Vec<Block> {
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let edge = width.saturating_sub(1);
        let mut out: Vec<Block> = Vec::new();
        let Some(p) = &self.assistant.page else {
            return out;
        };
        let form = fit.form();
        // Said once over them all.
        let rereads = self.page_rereads(width, form);
        let mut above_open = false;
        // The titles of the answered ones share a column, which stays where it is.
        let titles: HashMap<i64, String> = p
            .order
            .iter()
            .filter_map(|id| {
                let i = p.items.get(id).cloned().or_else(|| self.page_item(*id))?;
                Some((*id, self.assistant_title(&i, now_ms)))
            })
            .collect();
        let title_w = titles
            .values()
            .map(|t| t.width())
            .max()
            .unwrap_or(0)
            .min(if width >= WIDE { edge / 2 } else { 24 });
        let undo = self.undo_works();
        let mut single = true;
        for id in &p.order {
            let sel = Sel::Item(*id);
            let selected = p.cursor.as_ref() == Some(&sel);
            let title = titles.get(id).cloned().unwrap_or_default();
            // Its notes are first, and have the title.
            let room = edge.saturating_sub(title_w + 4);
            let stand = self.page_stand(*id);
            // Under an open decision its lost ones are its last lines.
            let beside = self.assistant.noted(*id)
                || matches!(stand, Stand::Answered(_) | Stand::Queued | Stand::Gone);
            let (notes, below) = match beside {
                true => (
                    self.note_lines(*id, selected, room, title_w + 4, edge),
                    Vec::new(),
                ),
                false => {
                    let room = edge.saturating_sub(INDENT);
                    (
                        Vec::new(),
                        self.note_lines(*id, selected, room, INDENT, edge),
                    )
                }
            };
            let (whole_title, on) = (title.clone(), selected && notes.is_empty());
            let title = if notes.is_empty() {
                title
            } else {
                String::new()
            };
            let line_at = |title_w: usize, rest: Vec<Span<'static>>| {
                let mut spans = vec![
                    Span::styled(if on { "❯ " } else { "  " }, lavender),
                    Span::styled(pad_cols(&clip_cols(&title, title_w), title_w + 2), grey),
                ];
                spans.extend(rest);
                let mut l = CardLines::default();
                l.push(Line::from(spans));
                l
            };
            let line = |rest: Vec<Span<'static>>| line_at(title_w, rest);
            let is_open = notes.is_empty() && matches!(stand, Stand::Open | Stand::Returned);
            let kept = match self.assistant.words_left(*id) {
                0 => String::new(),
                n => format!(" · {n} kept, not sent"),
            };
            let mut block = match stand {
                Stand::Answered(a) if a.words.reply.asking().is_some() => {
                    let (tail, back) = self.answer_tail(a, width < WIDE, now);
                    let what = a.words.reply.asking().unwrap_or_default();
                    let mut rest = vec![Span::styled(
                        format!("{} · {tail}", asking_words(what)),
                        grey,
                    )];
                    if back && undo {
                        let key = if width < WIDE {
                            " undo"
                        } else {
                            " take it back"
                        };
                        rest.extend([
                            Span::styled(" · ", grey),
                            Span::styled("u", lavender),
                            Span::styled(key, grey),
                        ]);
                    }
                    rest.push(Span::styled(kept, Style::new().fg(AMBER)));
                    line(rest)
                }
                Stand::Answered(a) => {
                    let (mut tail, back) = self.answer_tail(a, width < WIDE, now);
                    let key = if width < WIDE {
                        " · u undo"
                    } else {
                        " · u take it back"
                    };
                    let whole = option_label(&one_line(&a.words.text));
                    let front = a.in_front.as_deref().map(one_line).unwrap_or_default();
                    let mut named = front.is_empty();
                    let (mut l, cut) = match a.words.asks().filter(|_| back) {
                        Some(asks) => {
                            let row = HeldRow {
                                words: &whole,
                                asks,
                                tail: &tail,
                                kept: &kept,
                                undo,
                                take: self.undo_key_of(width),
                            };
                            let (w, rest, all) = row.fit(width, title_w);
                            (line_at(w, rest), !all)
                        }
                        None => {
                            // Where `esc` comes first only beside all of the words.
                            let fits = |key: &str| {
                                let said = "you said \"\" · ".width() + whole.width();
                                said + tail.width() + kept.width() + key.width() <= room
                            };
                            let key = match undo {
                                true => key,
                                false => self.undo_key_of(width),
                            };
                            let back = back && !key.is_empty() && (undo || fits(key));
                            // The words come first.
                            let least = "you said \"\" · ".width() + key.width() + kept.width();
                            let least = least + whole.width().min(2 * NAME_MIN);
                            let (mut room, mut title_w) = (room, title_w);
                            if tail.starts_with(WITH_ITS) && tail.width() + least > room {
                                tail = tail.replacen("sends in ", "in ", 1);
                                let short = tail.replacen(WITH_ITS, "", 1);
                                // The key line has the seconds, too.
                                if tail.width() + least > room && back {
                                    tail = WITH_ITS.trim_end_matches(" · ").to_owned();
                                }
                                // The title gives way, as far as it still tells what it is.
                                let more = (tail.width() + least).saturating_sub(room);
                                if title_w >= more + 2 * NAME_MIN || more == 0 {
                                    (room, title_w) = (room + more, title_w - more);
                                } else {
                                    tail = short;
                                }
                            }
                            let after = 3
                                + tail.width()
                                + kept.width()
                                + if back { key.width() } else { 0 };
                            let max = room.saturating_sub(after + "you said \"\"".len()).max(4);
                            let mut words = clip_cols(&whole, max);
                            let mut images = hidden_images(&whole, &words);
                            if !images.is_empty() {
                                let max = max.saturating_sub(images.width()).max(4);
                                words = clip_cols(&whole, max);
                                images = hidden_images(&whole, &words);
                            }
                            let cut = words != whole;
                            // What went in front of them, where there is room for all of it.
                            let left = max.saturating_sub(words.width() + images.width());
                            named |= !cut && front.width() < left;
                            let lead = match named && !front.is_empty() {
                                true => format!("{front} "),
                                false => String::new(),
                            };
                            let mut rest = vec![
                                Span::styled("you said \"", grey),
                                Span::styled(lead, grey),
                                Span::raw(words),
                                Span::styled(format!("\"{images} · {tail}"), grey),
                            ];
                            if back {
                                rest.extend(undo_key(key));
                            }
                            rest.push(Span::styled(kept, Style::new().fg(AMBER)));
                            (line_at(title_w, rest), cut)
                        }
                    };
                    // Under the cursor, all of what was cut.
                    if selected && (cut || !named) {
                        let wide = edge.saturating_sub(INDENT + LABEL).max(8);
                        if !front.is_empty() {
                            let said = pad("you said", LABEL);
                            l.push(Line::from(vec![
                                Span::styled(format!("{}{said}", " ".repeat(INDENT)), grey),
                                Span::styled(clip_cols(&front, wide), grey),
                            ]));
                        }
                        let whole = crate::fleet::guess::plain(&a.words.text);
                        let all = super::wrap(&whole, wide);
                        let more = all.len() > 3;
                        for (n, t) in all.into_iter().take(3).enumerate() {
                            let first = n == 0 && front.is_empty();
                            let label = if first { "you said" } else { "" };
                            let dots = if n == 2 && more { "…" } else { "" };
                            l.push(Line::from(vec![
                                Span::raw(" ".repeat(INDENT)),
                                Span::styled(pad(label, LABEL), grey),
                                Span::raw(format!("{t}{dots}")),
                            ]));
                        }
                    }
                    l
                }
                Stand::Off => line(vec![Span::styled(
                    if p.last_x.last() == Some(id) {
                        "off the list · u to bring it back"
                    } else {
                        "off the list"
                    },
                    grey,
                )]),
                Stand::Returned if !notes.is_empty() => {
                    let r = self.assistant.returned.get(id);
                    let said = r.map(|r| one_line(&r.said())).unwrap_or_default();
                    line(vec![Span::styled(
                        clip_cols(&said, room),
                        Style::new().fg(AMBER),
                    )])
                }
                Stand::Queued => match self.assistant.has_words(*id) && !selected {
                    true => line(vec![Span::styled(
                        "your words, not sent",
                        Style::new().fg(AMBER),
                    )]),
                    false => CardLines::default(),
                },
                // The server took the answer that is lost for the end of it: the note says it all.
                Stand::Gone if !notes.is_empty() => {
                    match self.assistant.has_words(*id) && !selected {
                        true => line(vec![Span::styled(
                            "your words, not sent",
                            Style::new().fg(AMBER),
                        )]),
                        false => CardLines::default(),
                    }
                }
                Stand::Gone => match self.assistant.has_words(*id) {
                    true => line(vec![
                        Span::styled("resolved without you · ", grey),
                        Span::styled("your words, not sent", Style::new().fg(AMBER)),
                    ]),
                    false => {
                        let i = self.assistant.listed(*id);
                        let said = i.and_then(|i| i.answered.as_ref()).map(|a| {
                            let text = one_line(&a.text);
                            format!("answered in the session at {}: \"{text}\"", clock(a.at))
                        });
                        let moved = "resolved without you · the session moved on";
                        let said = said.unwrap_or_else(|| moved.to_owned());
                        line(vec![Span::styled(clip(&said, room), grey)])
                    }
                },
                Stand::Theirs if !selected => {
                    let said = p
                        .items
                        .get(id)
                        .and_then(|i| i.reply.as_deref())
                        .map(one_line)
                        .unwrap_or_default();
                    line(vec![Span::styled(
                        clip(&format!("I said \"{said}\""), room),
                        grey,
                    )])
                }
                _ => match self.page_item(*id).map(|i| AItem {
                    reread: i.reread && !rereads,
                    ..i
                }) {
                    Some(i) if selected => {
                        self.page_open_decision(&i, &title, width, fit.open, now_ms, now)
                    }
                    Some(i) => self.page_closed_decision(&i, &title, width, form, now_ms),
                    None => continue,
                },
            };
            if !notes.is_empty() {
                let mut l = CardLines::default();
                for (n, rest) in notes.into_iter().enumerate() {
                    if n > 0 {
                        l.push(rest);
                        continue;
                    }
                    let mark = if selected { "❯ " } else { "  " };
                    let title = pad_cols(&clip_cols(&whole_title, title_w), title_w + 2);
                    let mut spans = vec![Span::styled(mark, lavender), Span::styled(title, grey)];
                    spans.extend(rest.spans);
                    l.push(Line::from(spans));
                }
                l.lines.append(&mut block.lines);
                block = l;
            }
            for (n, mut l) in below.into_iter().enumerate() {
                if n == 0 {
                    l.spans.insert(0, Span::raw(" ".repeat(INDENT)));
                }
                block.push(l);
            }
            if selected && !is_open && !matches!(self.page_stand(*id), Stand::Theirs) {
                self.words_under(&mut block, *id, edge);
            }
            let one = !is_open && !(selected && block.len() > 1);
            out.push(Block {
                sel: Some(sel),
                gap: !out.is_empty()
                    && !(one && single)
                    && if selected || above_open {
                        fit.around
                    } else {
                        fit.between
                    },
                out: block,
            });
            single = one;
            above_open = selected;
        }
        let said = |text: String, gap: bool| Block {
            sel: None,
            gap,
            out: CardLines {
                lines: vec![Line::styled(text, grey)],
                ..CardLines::default()
            },
        };
        let nothing = self.page_open_ids().is_empty() && self.page_lost() == 0;
        if nothing && self.todos_open().next().is_none() {
            let short = p.project.rsplit('/').next().unwrap_or_default();
            let what = if p.order.is_empty() && p.todos.is_empty() {
                ""
            } else {
                "else "
            };
            let place = if short.is_empty() {
                "here".to_owned()
            } else {
                format!("in {}", project_name(short))
            };
            out.push(said(format!(" Nothing {what}{place} needs you."), true));
        }
        let mut first = true;
        for s in SECTIONS {
            let (rows, older) = self.page_rows(s);
            if rows.is_empty() {
                continue;
            }
            let open = p.open.contains(&s);
            let sel = Sel::Section(s);
            let selected = p.cursor.as_ref() == Some(&sel);
            let name = match s {
                Section::Working if p.project.is_empty() => "Other sessions".to_owned(),
                Section::Working => "Working".to_owned(),
                Section::Other | Section::Older => "Other sessions".to_owned(),
                Section::ToCheck => "To check".to_owned(),
                Section::Handled => "Answered for you".to_owned(),
                Section::Jobs => "Your jobs".to_owned(),
            };
            let of = rows.len() + older;
            let mut text = format!("{name}  {of} {}", if open { "▾" } else { "▸" });
            if s == Section::Handled {
                text.push_str(&format!("  since {}", clock(self.assistant.since)));
            }
            let mut head = if selected {
                vec![Span::styled("❯ ", lavender), Span::styled(text, lavender)]
            } else {
                vec![Span::styled(format!(" {text}"), grey)]
            };
            if !open && matches!(s, Section::Working | Section::Other) && !p.project.is_empty() {
                let used = head.iter().map(Span::width).sum::<usize>() + 2;
                head.push(Span::raw("  "));
                head.extend(self.session_names(s, edge.saturating_sub(used)));
            }
            if let (Section::Jobs, false, Some(Sel::Item(id))) = (s, open, rows.first()) {
                let job = self.page_item(*id).map(|i| self.job_line(&i, now_ms));
                let used = head.iter().map(Span::width).sum::<usize>() + 4;
                let job = clip(&job.unwrap_or_default(), edge.saturating_sub(used));
                head.push(Span::styled(format!("  {job}"), grey));
            }
            let mut l = CardLines::default();
            l.push(Line::from(head));
            out.push(Block {
                sel: Some(sel),
                gap: first || (fit.between && open),
                out: l,
            });
            first = false;
            if !open {
                continue;
            }
            for sel in rows {
                let selected = p.cursor.as_ref() == Some(&sel);
                let l = match &sel {
                    Sel::Session(id) => {
                        let mut l = self.session_row(id, selected, width, now_ms, now);
                        if let Some(say) = self.assistant.says.get(id).filter(|_| selected) {
                            self.words_under(&mut l, *say, edge);
                        }
                        l
                    }
                    Sel::Item(id) => {
                        let Some(i) = self.page_item(*id) else {
                            continue;
                        };
                        let title = self.assistant_title(&i, now_ms);
                        if s == Section::Handled {
                            let mut l = self.answered_for_you(&i, selected, edge);
                            if selected {
                                self.words_under(&mut l, *id, edge);
                            }
                            l
                        } else if selected {
                            self.page_open_decision(&i, &title, width, fit.open, now_ms, now)
                        } else {
                            self.page_closed_decision(&i, &title, width, 1, now_ms)
                        }
                    }
                    _ => continue,
                };
                out.push(Block {
                    sel: Some(sel),
                    gap: false,
                    out: l,
                });
            }
            if older > 0 {
                let sel = Sel::Section(Section::Older);
                let on = p.cursor.as_ref() == Some(&sel);
                let lead = if on { "❯   " } else { "    " };
                let style = if on { lavender } else { grey };
                let mut l = CardLines::default();
                l.push(Line::styled(format!("{lead}{older} older ▸"), style));
                out.push(Block {
                    sel: Some(sel),
                    gap: false,
                    out: l,
                });
            }
        }
        out
    }

    /// Who is in a folded section, in the order of its rows: as many as fit in `room`, and how many
    /// more. One that asks is in amber.
    fn session_names(&self, s: Section, room: usize) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let names: Vec<(String, bool)> = (self.page_section(s).iter())
            .filter_map(|sel| match sel {
                Sel::Session(id) => Some((
                    clip(&one_line(&self.session_name(id)), 32),
                    (self.assistant_session(id)).is_some_and(|s| needs_input(&s.info)),
                )),
                _ => None,
            })
            .collect();
        let more = |n: usize| match names.len() - n {
            0 => String::new(),
            left => format!(" · +{left}"),
        };
        let long = |n: usize| {
            let own: usize = names[..n].iter().map(|(t, _)| t.chars().count() + 3).sum();
            own.saturating_sub(3) + more(n).chars().count()
        };
        // One at least, cut where that is too long.
        let n = (1..=names.len()).rev().find(|n| long(*n) <= room);
        let n = n.unwrap_or(1).min(names.len());
        let mut out: Vec<Span<'static>> = Vec::new();
        for (name, asks) in &names[..n] {
            if !out.is_empty() {
                out.push(Span::styled(" · ", grey));
            }
            let left = room.saturating_sub(more(n).chars().count()).max(4);
            let color = if *asks { AMBER } else { GREY };
            out.push(Span::styled(clip(name, left), Style::new().fg(color)));
        }
        out.push(Span::styled(more(n), grey));
        out
    }

    /// What session `id` is called: as the fleet has it, or as it was when the owner wrote to it.
    fn session_name(&self, id: &str) -> String {
        let say = self.assistant.says.get(id).copied();
        match (self.assistant_session(id), say) {
            (Some(s), _) => s.info.name.clone(),
            (None, Some(say)) => self
                .say_item_of(say)
                .map_or_else(String::new, |i| i.name.clone()),
            _ => String::new(),
        }
    }

    /// The owner's words for `id` under its row, as they are or being typed.
    fn words_under(&self, out: &mut CardLines, id: i64, edge: usize) {
        let st = &self.assistant;
        let writing = st.says_at(id);
        let place = Place::on_page(edge + 1);
        let from = out.len();
        let kept = st.replies.get(&id);
        if let Some(r) = st.waiting(id).or(kept) {
            parts::row_words(out, r, writing, &place);
        }
        if let Some(r) = kept {
            parts::gone_lines(out, r, writing, &place);
        }
        if let Some(c) = st.compose.as_ref().filter(|c| c.id == id) {
            parts::note_lines(out, &c.text, &place);
        }
        self.image_links(out, from, id);
        if st.here() == Some(id) {
            self.sending_lines(out, (INDENT, INDENT + LABEL, edge), from);
        }
        if out.len() > from {
            out.keep = Some((from, out.len()));
        }
    }

    /// A session's row: what it is doing or how it ended, or how the owner's words to it stand.
    /// At its right its age, as the sessions list has it. Under the cursor what has no room on the
    /// row goes on under it.
    fn session_row(
        &self,
        id: &str,
        selected: bool,
        width: usize,
        now_ms: u64,
        now: Instant,
    ) -> CardLines {
        let edge = width.saturating_sub(1);
        let s = self.assistant_session(id);
        let when = s.map(|s| age(now_ms, work_age(&s.info)));
        let when = when.unwrap_or_default();
        // They are at its to-do while the cursor is there.
        let at_todo = self.todo_here().is_some_and(|t| t.session_id == id);
        let say = self.assistant.says.get(id).copied().filter(|_| !at_todo);
        let place = (SAID_AT, width, when.width());
        let own = self.session_says(s);
        let (mut said, aged) = self.said_rows(say, selected, place, own, now);
        let first = match said.is_empty() {
            true => Line::default(),
            false => said.remove(0),
        };
        let left = session_line(&self.session_name(id), selected, first.spans).spans;
        let when = if aged { when } else { String::new() };
        let mut out = CardLines::default();
        let when = vec![Span::styled(when, Style::new().fg(GREY))];
        out.push(ends(left, when, edge));
        out.lines.extend(said);
        out
    }

    /// How the owner's words `say` to a session stand, else `own`, its own: the first line goes on
    /// after what is before column `at`, the others are whole. Whether the first has room for
    /// `when_w` columns at the right end of the page, which is `width` wide.
    fn said_rows(
        &self,
        say: Option<i64>,
        selected: bool,
        (at, width, when_w): (usize, usize, usize),
        own: Vec<Span<'static>>,
        now: Instant,
    ) -> (Vec<Line<'static>>, bool) {
        let edge = width.saturating_sub(1);
        let (grey, amber) = (Style::new().fg(GREY), Style::new().fg(AMBER));
        let st = &self.assistant;
        let sent = say.and_then(|say| st.answer_of(say));
        let whole = edge.saturating_sub(at + 2);
        // Its notes come first; the row's own line is the first of all there is.
        let notes = say.map_or_else(Vec::new, |say| {
            let room = whole.saturating_sub(if width >= WIDE { when_w + 2 } else { 0 });
            self.note_lines(say, selected, room, at, edge)
        });
        let mut room = whole.saturating_sub(when_w);
        let mut most = SAID_MOST;
        let mut under = Vec::new();
        let mut aged = true;
        let said = if let Some(a) = sent {
            let (tail, back) = self.answer_tail(a, true, now);
            let key = match back {
                // As on a decision's line: the words need the room.
                true if width < WIDE => " · u undo",
                true => " · u take it back",
                false => "",
            };
            let words = one_line(&a.words.text);
            let n = |s: &str| s.width();
            let first = self.undo_key_of(width);
            let all = n("you said \"\" · ") + n(&words) + n(&tail) + n(first);
            let key = match self.undo_works() {
                true => key,
                false if back && all <= room => first,
                false => "",
            };
            let back = back && !key.is_empty();
            let after = n("you said \"\" · ") + n(&tail) + n(key);
            // The owner's words need the room where it is narrow.
            aged = width >= WIDE;
            let wide = if aged { room } else { whole + 2 };
            let mut spans = Vec::new();
            if selected && n(&words) + after > wide {
                // Said once: whole, under the row.
                aged = true;
                under = said_lines(&a.words.text, edge);
            } else {
                room = wide;
                let left = room.saturating_sub(after);
                spans.push(Span::styled("you said \"", grey));
                spans.push(Span::raw(clip_cols(&words, left.max(4))));
                spans.push(Span::styled("\" · ", grey));
            }
            spans.push(Span::styled(tail, grey));
            if back {
                spans.extend(undo_key(key));
            }
            spans
        } else {
            let returned = say.and_then(|say| st.returned.get(&say));
            let kept = say.and_then(|say| st.replies.get(&say));
            let kept = kept.filter(|r| r.has_words() && !selected);
            match (returned, kept) {
                (Some(r), _) => {
                    // Why it is back is read whole.
                    most = parts::SAY_MOST;
                    vec![Span::styled(one_line(&r.said()), amber)]
                }
                (None, Some(r)) => vec![Span::styled(format!("{}, not sent", r.count()), amber)],
                _ if !notes.is_empty() => Vec::new(),
                _ => own,
            }
        };
        let mut lines = if said.is_empty() {
            Vec::new()
        } else if selected {
            wrap_spans(said, room.max(8))
        } else {
            vec![cut_spans(said, room)]
        };
        if lines.len() > most {
            // The last one goes on past its end, to be cut with the mark that says so.
            let next = lines.swap_remove(most);
            lines.truncate(most);
            if let Some(last) = lines.last_mut() {
                last.push(Span::raw(" "));
                last.extend(next);
                *last = cut_spans(std::mem::take(last), room);
            }
        }
        if !notes.is_empty() {
            aged = width >= WIDE;
        }
        let mut out = notes;
        for mut spans in lines {
            if !out.is_empty() {
                spans.insert(0, Span::raw(" ".repeat(at)));
            }
            out.push(Line::from(spans));
        }
        out.extend(under);
        (out, aged)
    }

    /// The notes of `id`, each with the machine that has it: the first line goes on after a title,
    /// the others start at column `at`. The words are beside that in `room` columns, else whole under
    /// it: always under the cursor.
    fn note_lines(
        &self,
        id: i64,
        selected: bool,
        room: usize,
        at: usize,
        edge: usize,
    ) -> Vec<Line<'static>> {
        let grey = Style::new().fg(GREY);
        let mut out: Vec<Line<'static>> = Vec::new();
        for n in self.assistant.notes_of(id).filter(|n| n.shows()) {
            let (tail, lost) = (self.note_tail(n, false), n.lost);
            let color = if lost { Style::new().fg(AMBER) } else { grey };
            let words = one_line(&n.text);
            let left = room.saturating_sub("you said \"\" · ".width() + tail.width());
            let mut under = Vec::new();
            let mut rows = if words.width() <= left || (!selected && left >= NAME_MIN) {
                vec![vec![
                    Span::styled("you said \"", grey),
                    Span::raw(clip_cols(&words, left)),
                    Span::styled("\" · ", grey),
                    Span::styled(tail, color),
                ]]
            } else if selected || lost {
                under = said_lines(&n.text, edge);
                wrap_spans(vec![Span::styled(tail, color)], room.max(8))
            } else {
                let short = self.note_tail(n, true);
                let left = room.saturating_sub("you said \"\" · ".width() + short.width());
                vec![match left >= NAME_MIN.min(words.width()) {
                    true => vec![
                        Span::styled("you said \"", grey),
                        Span::raw(clip_cols(&words, left)),
                        Span::styled("\" · ", grey),
                        Span::styled(short, grey),
                    ],
                    false => cut_spans(vec![Span::styled(tail, grey)], room),
                }]
            }
            .into_iter();
            let lead = |spans: Vec<Span<'static>>| {
                let mut all = vec![Span::raw(" ".repeat(at))];
                all.extend(spans);
                Line::from(all)
            };
            if out.is_empty() {
                out.extend(rows.next().map(Line::from));
            }
            out.extend(rows.map(lead));
            out.extend(under);
        }
        out
    }

    /// What a session says on its row: what it asks, how it ended, what it said last.
    fn session_says(&self, s: Option<&FleetSession>) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let Some(s) = s else {
            return vec![Span::styled("no longer in the fleet", grey)];
        };
        if s.offline_since.is_some() {
            return vec![Span::styled(self.offline_words(&s.machine), grey)];
        }
        let no_project = (self.assistant.page.as_ref()).is_some_and(|p| p.project.is_empty());
        let last = |t: &Option<String>| t.as_deref().map(one_line).unwrap_or_default();
        let after = |lead: &str, text: String| match text.is_empty() {
            true => lead.to_owned(),
            false => format!("{lead} · {text}"),
        };
        if no_project {
            return vec![Span::styled(one_line(&summary(s)), grey)];
        }
        if needs_input(&s.info) {
            let asks = s.info.needs.as_ref().or(s.info.detail.as_ref()).cloned();
            let text = after("asks", last(&asks));
            return vec![Span::styled(text, Style::new().fg(AMBER))];
        }
        let detail = last(&s.info.detail);
        let ended = work_group(&s.info) == Group::Completed;
        match s.info.state {
            SessionState::Failed => vec![
                Span::styled("failed", Style::new().fg(RED)),
                Span::styled(after("", detail), grey),
            ],
            SessionState::Stopped => vec![Span::styled(after("stopped", detail), grey)],
            _ if ended && detail.is_empty() => vec![Span::styled("done", grey)],
            _ if ended => vec![Span::styled(detail, grey)],
            _ => vec![Span::styled(one_line(&summary(s)), grey)],
        }
    }

    fn assistant_session(&self, id: &str) -> Option<&FleetSession> {
        self.snap.sessions.iter().find(|s| s.info.session_id == id)
    }

    /// Which session, what risk and how long, for the right of a title.
    fn page_meta(&self, i: &AItem, wide: bool, now_ms: u64) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let mut out = Vec::new();
        if wide && !i.name.is_empty() {
            out.push(Span::styled(clip(&one_line(&i.name), 32), grey));
        }
        if let Some(t) = real_risk(i) {
            if !out.is_empty() {
                out.push(Span::styled(" · ", grey));
            }
            out.push(Span::styled(t, Style::new().fg(RED)));
        }
        let when = waited(i, now_ms);
        let sep = if out.is_empty() { "" } else { " · " };
        out.push(Span::styled(format!("{sep}{when}"), grey));
        out
    }

    /// What the owner meets on opening a decision, short: the reply to agree with, or that
    /// there is none and how many answers there are.
    pub(super) fn page_hint(&self, i: &AItem, max: usize, now_ms: u64) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let one = |t: String| vec![Span::styled(clip(&t, max), grey)];
        if let Some(t) = self.assistant.unsent(i.id, max) {
            return vec![Span::styled(clip(&t, max), Style::new().fg(AMBER))];
        }
        if self
            .assistant
            .overview
            .as_ref()
            .is_some_and(|ov| ov.judging.contains(&i.session_id))
        {
            return one("reading it…".into());
        }
        let card = self.assistant.page.as_ref().and_then(|p| p.read.get(&i.id));
        let fill = self.dialog_fill(i);
        // What its session was asked comes first.
        let asked = self
            .owed(i)
            .filter(|o| fill.is_some() && !matches!(o.stage, Stage::Offered | Stage::Barred));
        if let Some(o) = asked {
            let h = self.owed_hint(&o);
            return vec![Span::styled(clip(&h.content, max), h.style)];
        }
        if let Some(h) = fill.as_ref().and_then(|f| self.dialog_closed(i, f)) {
            return one(h);
        }
        let b = self.assistant_brief_of(i, card, now_ms);
        if let Some(o) = &b.owed {
            let h = self.owed_hint(o);
            return vec![Span::styled(clip(&h.content, max), h.style)];
        }
        let quoted = |lead: &str, words: &str| {
            let words = clip(words, max.saturating_sub(lead.len() + 3).max(8));
            vec![
                Span::styled(format!("{lead} \""), grey),
                Span::raw(words),
                Span::styled("\"", grey),
            ]
        };
        // A brief may lack what its dialog has.
        let lacks = matches!(b.rec, Rec::NoLean(_) | Rec::Ask(_)) && b.look_first.is_none();
        let pick = fill.as_ref().filter(|_| lacks).and_then(App::dialog_pick);
        if let Some((guess, words)) = pick {
            return match guess {
                true => one(format!(
                    "guess \"{}\"",
                    clip(&words, max.saturating_sub(8).max(8))
                )),
                false => quoted("I'd say", &words),
            };
        }
        match &b.rec {
            Rec::Say(t) if b.guess => {
                let words = first_sentence(&option_label(t)).0;
                let words = clip(&words, max.saturating_sub("guess \"\"".len()).max(8));
                vec![Span::styled(format!("guess \"{words}\""), grey)]
            }
            Rec::Parts => one(parts::parts_hint(&b)),
            Rec::Say(t) => {
                let words = first_sentence(&option_label(t)).0;
                quoted("I'd say", &words)
            }
            Rec::Open => one("answer in the session".into()),
            Rec::TakeOff => one("I'd take it off the list".into()),
            Rec::Leave(_) => one("I'd leave it".into()),
            Rec::Keep => one("check what I said".into()),
            Rec::NoLean(_) | Rec::Ask(_) => {
                let open = self.assistant_open_of(i);
                let peek = card.and_then(|c| c.peek.as_ref());
                let see = i.looks.iter().filter(|l| l.wont.is_none()).count();
                let none = match (&b.look_first, see) {
                    (Some(_), 0) => "look first".to_owned(),
                    // Something to open is said rather than how many answers it has.
                    (Some(_), n) => return one(format!("look first · {n} to see")),
                    (None, _) => "no suggestion".to_owned(),
                };
                match super::picks(i, peek, open.as_ref()).0.len() {
                    0 => one(none),
                    1 => one(format!("{none} · 1 option")),
                    n => one(format!("{none} · {n} options")),
                }
            }
        }
    }

    /// A decision the cursor is not on: two lines, or one where there are many.
    fn page_closed_decision(
        &self,
        i: &AItem,
        title: &str,
        width: usize,
        form: u8,
        now_ms: u64,
    ) -> CardLines {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let edge = width.saturating_sub(1);
        let mut out = CardLines::default();
        let w = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
        let amber = Style::new().fg(AMBER);
        let returned = self.assistant.returned.get(&i.id);
        let back = returned.map(|r| r.said());
        let not_asked = self
            .assistant
            .not_asked(i.id)
            .filter(|_| returned.is_none());
        // Answers that were not sent, where the suggestion was.
        let count = self.assistant.unsent_count(i.id);
        let unsent = self.assistant.unsent(i.id, edge / 2);
        let whole = self.assistant_whole_title(i, now_ms);
        // Bold is what waits for the owner.
        let name = if self.ask_waits(i) { grey } else { bold };
        let row = |title: &str, right: Vec<Span<'static>>| {
            let room = edge.saturating_sub(w(&right) + 4);
            // The rest of a sentence that stands for a topic follows, where all of it fits.
            let short = title.trim_end_matches('…');
            let rest = whole.strip_prefix(short);
            let left = match rest.filter(|_| whole.chars().count() <= room) {
                Some(rest) => vec![
                    Span::raw("  "),
                    Span::styled(short.to_owned(), name),
                    Span::styled(rest.to_owned(), grey),
                ],
                None => vec![Span::raw("  "), Span::styled(clip(title, room), name)],
            };
            ends(left, right, edge)
        };
        let b = self.assistant_brief_of(i, None, now_ms);
        // A brief from before topics is named after what it needs: once is enough here.
        if form > 0 || (b.topic.is_none() && back.is_none() && not_asked.is_none()) {
            let when = waited(i, now_ms);
            let right = match unsent.or(not_asked.map(str::to_owned)) {
                Some(t) => vec![
                    Span::styled(clip(&t, edge / 2), amber),
                    Span::styled(format!(" · {when}"), grey),
                ],
                // Nothing to answer: whose it is.
                None if SENT_KINDS.contains(&i.kind.as_str()) => {
                    self.page_meta(i, width >= WIDE, now_ms)
                }
                None => {
                    let hint = self.page_hint(i, (edge / 2).saturating_sub(6), now_ms);
                    // Its one line has all that two would, where the title leaves room for it.
                    let named = form == 0 && width >= WIDE && !i.name.is_empty();
                    let name = named.then(|| clip(&one_line(&i.name), 32));
                    let with = |options: bool, named: bool| {
                        let mut r = hint.clone();
                        if let Some(s) = r.last_mut().filter(|_| !options) {
                            if let Some(at) = s.content.rfind(" · ") {
                                if s.content.ends_with(" options") || s.content.ends_with(" option")
                                {
                                    s.content = s.content[..at].to_owned().into();
                                }
                            }
                        }
                        if let Some(name) = name.as_ref().filter(|_| named) {
                            r.push(Span::styled(format!(" · {name}"), grey));
                        }
                        r.push(Span::styled(format!(" · {when}"), grey));
                        r
                    };
                    let long = whole.chars().count();
                    [(true, true), (false, true)]
                        .into_iter()
                        .map(|(options, named)| with(options, named))
                        .find(|r| 2 + long + 2 <= edge.saturating_sub(w(r)))
                        .unwrap_or_else(|| with(false, false))
                }
            };
            out.push(row(title, right));
            return out;
        }
        let right = match back.or(not_asked.map(str::to_owned)) {
            Some(t) => vec![Span::styled(clip(&t, edge / 2), amber)],
            None => {
                let long = self.page_meta(i, true, now_ms);
                match title.width() + w(&long) + 4 <= edge {
                    true => long,
                    false => self.page_meta(i, false, now_ms),
                }
            }
        };
        let drawn = clip(title, edge.saturating_sub(w(&right) + 4));
        out.push(row(title, right));
        let hint = match (unsent, count) {
            // Why it was not sent is at the right of its title.
            (Some(_), Some(c)) if returned.is_some_and(|r| !r.unconfirmed) => {
                vec![Span::styled(format!("{c} kept"), amber)]
            }
            (Some(t), _) => vec![Span::styled(clip(&t, edge / 2), amber)],
            _ => self.page_hint(i, 48, now_ms),
        };
        let room = edge.saturating_sub(INDENT + w(&hint) + 4);
        out.push(ends(
            vec![
                Span::raw(" ".repeat(INDENT)),
                // The line it has when it is open.
                Span::styled(
                    row_line(i, needs_line(&b, &drawn).unwrap_or_default(), room),
                    grey,
                ),
            ],
            hint,
            edge,
        ));
        out
    }

    /// What the assistant answered by itself: each question with its answer, as the tool writes them
    /// down, and what it rests on.
    fn answered_for_you(&self, i: &AItem, selected: bool, edge: usize) -> CardLines {
        let grey = Style::new().fg(GREY);
        let mut rows: Vec<(String, String)> = (i.answers.iter())
            .map(|a| {
                let mut said = a.picked.clone();
                said.extend(a.words.clone());
                let mut said = one_line(&said.join(", "));
                if let Some(n) = a.note.as_deref() {
                    said.push_str(&format!(" · note: {}", one_line(n)));
                }
                (one_line(&a.question), said)
            })
            .collect();
        if rows.is_empty() {
            let asked = i.question.as_deref().map(without_options);
            let asked = asked.map_or_else(|| i.name.clone(), one_line);
            let said = i.reply.as_deref().map(one_line);
            rows.push((asked, said.unwrap_or_else(|| "(not kept)".into())));
        }
        let why = |question: &str| {
            let of = i.brief.iter().flat_map(|b| &b.dialog);
            let mut of = of.filter(|q| one_line(&q.question) == question);
            let why = of.find_map(|q| q.why.as_deref()).unwrap_or(&i.reason);
            match one_line(why) {
                w if w.is_empty() => w,
                w => super::sentence(&w),
            }
        };
        let mut out = CardLines::default();
        let when = clock(i.created_at);
        let mut right = vec![Span::styled(
            format!("{} · {when}", clip(&one_line(&i.name), 32)),
            grey,
        )];
        for (n, (question, said)) in rows.iter().enumerate() {
            let mark = if selected && n == 0 { "❯ " } else { "  " };
            let right = std::mem::take(&mut right);
            let taken: usize = right.iter().map(Span::width).sum();
            let room = edge.saturating_sub(taken + 6 + 2);
            // The answer has the room first.
            let said = clip_cols(said, room.saturating_sub(14).max(8));
            let asked = clip_cols(question, room.saturating_sub(said.width() + 3).max(8));
            let left = vec![
                Span::styled(mark, Style::new().fg(LAVENDER)),
                Span::styled("  · ", grey),
                Span::raw(asked),
                Span::styled(" → ", grey),
                Span::raw(said),
            ];
            out.push(ends(left, right, edge));
            let why = why(question);
            if !why.is_empty() {
                let why = clip_cols(&why, edge.saturating_sub(6));
                out.push(Line::styled(format!("      {why}"), grey));
            }
        }
        out
    }

    /// A job the owner put off, on the line of its folded section.
    fn job_line(&self, i: &AItem, now_ms: u64) -> String {
        let title = self.assistant_title(i, now_ms);
        match &i.later {
            Some(l) => format!(
                "{title} · you said \"{}\" at {}",
                one_line(&l.text),
                clock(l.at)
            ),
            None => title,
        }
    }

    /// How many rows of what the session said always stay above the dialog of `i`: a job is not read
    /// without it, unless too few of its steps would be left.
    pub(super) fn least_said(&self, i: &AItem, height: usize) -> usize {
        let beside = self.width as usize >= SIDE_FROM;
        usize::from(!beside && height >= ASKED && super::dialog::is_job(i))
    }

    /// How wide the page is and how many lines an open decision can have on it without scrolling,
    /// with the least around it.
    pub(super) fn page_space(&self) -> Option<(usize, usize)> {
        let key = self.page_key_of()?;
        let (width, height) = (page_width(self.width as usize), self.page + 1);
        let all = self.assistant_has();
        let last = rooms(width < WIDE, height < SHORT, false, Some((0, 0))).pop()?;
        let mut d = Drawn::default();
        let h = all.get(&key)?;
        self.page_head(&mut d, h, width, (last.form(), 0), self.wall_ms());
        // A line for what is above and one for what is below, where there is any.
        let marks = if self.page_stops().len() > 1 { 2 } else { 0 };
        Some((width, height.saturating_sub(d.out.len() + marks)))
    }

    /// The decision under the cursor, as its card has it.
    fn page_open_decision(
        &self,
        i: &AItem,
        title: &str,
        width: usize,
        fit: Fit,
        now_ms: u64,
        now: Instant,
    ) -> CardLines {
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let card = self.assistant.card.as_ref().filter(|c| c.id == i.id);
        let b = self.assistant_brief_of(i, card, now_ms);
        let changed = self.assistant.replies.get(&i.id).is_some_and(|r| r.changed);
        let right = match self.assistant.returned.get(&i.id) {
            _ if changed => vec![Span::styled(CHANGED, Style::new().fg(AMBER))],
            Some(r) => {
                let said = clip(&r.said(), edge / 2);
                vec![Span::styled(said, Style::new().fg(AMBER))]
            }
            None => match self.assistant.not_asked(i.id) {
                Some(said) => {
                    let said = clip(said, (edge * 2) / 3);
                    vec![Span::styled(said, Style::new().fg(AMBER))]
                }
                None => {
                    let meta = |named: bool| {
                        let mut meta = self.page_meta(i, named, now_ms);
                        if super::dialog::is_job(i) && !self.dialog_of(i).is_empty() {
                            let amber = Style::new().fg(AMBER);
                            meta.insert(0, Span::styled(" · ", Style::new().fg(GREY)));
                            meta.insert(0, Span::styled("a job for you", amber));
                        }
                        meta
                    };
                    let long = meta(wide);
                    // What it is called has the room before the name of its session.
                    let used: usize = long.iter().map(Span::width).sum();
                    match title.width() + used + 4 <= edge {
                        true => long,
                        false => meta(false),
                    }
                }
            },
        };
        let frame = page_frame(width, fit);
        match self.dialog_fill(i).or_else(|| self.dialog_past(i)) {
            Some(f) => self.dialog_block(i, title, &b, &f, right, &frame, self.dialog_waits(now)),
            None => self.decision_block(i, title, &b, card, right, &frame, now_ms),
        }
    }

    /// Beside the page on a wide screen: what the open decision's session said, and the last
    /// lines of its conversation, as its card has them.
    pub(super) fn assistant_side(&self, width: usize, height: usize) -> Option<CardLines> {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let card = self.assistant.card.as_ref().filter(|c| !c.full)?;
        let i = self.assistant.card_item()?;
        let peek = item_peek(&i, card.peek.as_ref());
        let mut out = CardLines::default();
        let open = self.assistant_open_of(&i).unwrap_or_default();
        let (target, asked_in) = self.item_target(&i);
        let linker = Linker {
            target: target.as_ref(),
            asked_in,
            prs: &open.prs,
            repo: crate::fleet::looks::repo_of(&i.project),
            looks: &i.looks,
            names: None,
            of: None,
        };
        let mut recent = CardLines::default();
        // Those lines are from where it is now.
        let now = self.assistant_session_of(&i);
        let now = now.and_then(|s| self.link_target(s));
        let linker_now = Linker {
            target: now.as_ref(),
            asked_in: false,
            ..linker
        };
        self.card_recent(&mut recent, card, &i, width, linker_now, true);
        out.push(Line::styled(" The session said", bold));
        match card_said(card, &i, peek) {
            Some(text) => {
                if let Some(at) = card_said_at(card, &i) {
                    out.right_align(vec![Span::styled(clock(at), grey)], width.saturating_sub(1));
                }
                message_lines(&mut out, &text, width.saturating_sub(2), linker);
                // Room for Recent under it.
                let most = height
                    .saturating_sub(recent.len().min(CARD_RECENT + 2))
                    .max(3);
                if out.len() > most {
                    out.lines.truncate(most - 1);
                    out.links.retain(|l| l.line < most - 1);
                    out.push(Line::from(vec![
                        Span::styled(" … ", grey),
                        Span::styled("→", Style::new().fg(LAVENDER)),
                        Span::styled(" shows the rest", grey),
                    ]));
                }
            }
            None => {
                if !card.requested || card.loading {
                    out.push(Line::styled(" reading it…", grey));
                } else {
                    out.push(Line::from(vec![
                        Span::styled(" couldn't read the session · ", grey),
                        Span::styled("→", Style::new().fg(LAVENDER)),
                        Span::styled(" card", grey),
                    ]));
                }
            }
        }
        let at = out.len();
        out.lines.extend(recent.lines);
        out.links.extend(recent.links.into_iter().map(|mut l| {
            l.line += at;
            l
        }));
        out.lines.truncate(height);
        out.links.retain(|l| l.line < height);
        Some(out)
    }
}

/// Where the open decision's lines go on a page of `width`.
pub(super) fn page_frame(width: usize, fit: Fit) -> Frame {
    Frame {
        lead: Span::styled("❯ ", Style::new().fg(LAVENDER)),
        indent: INDENT,
        text: INDENT + LABEL,
        edge: width.saturating_sub(1),
        fit,
        full: false,
    }
}

/// What `enter` does ([`App::enter_does`]): the footers say it, and the key does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enter {
    /// Nothing is given here.
    Empty,
    /// Nothing is written where the owner writes: that line closes.
    Close,
    /// What the words are for is no longer asked: nothing.
    Gone,
    /// On to the next question without an answer.
    Next,
    /// Nothing before the other questions have an answer too.
    Left,
    /// What is given goes.
    Send,
}

/// Where `u` is a letter until `esc`.
const ESC_FIRST: &str = " · esc, then u takes it back";

/// ` · u take it back` or [`ESC_FIRST`], with the keys in their colour.
fn undo_key(key: &str) -> Vec<Span<'static>> {
    let grey = Style::new().fg(GREY);
    let lavender = Style::new().fg(LAVENDER);
    if key == ESC_FIRST {
        return vec![
            Span::styled(" · ", grey),
            Span::styled("esc", lavender),
            Span::styled(", then ", grey),
            Span::styled("u", lavender),
            Span::styled(" takes it back", grey),
        ];
    }
    vec![
        Span::styled(" · ", grey),
        Span::styled("u", lavender),
        Span::styled(key.trim_start_matches(" · u").to_owned(), grey),
    ]
}

/// The row of a held answer that does something: what it does, the countdown and `u` never go.
struct HeldRow<'a> {
    /// The owner's, whole.
    words: &'a str,
    asks: &'a Asks,
    /// `sends in 5s`.
    tail: &'a str,
    /// The words that are kept beside it.
    kept: &'a str,
    /// Whether `u` takes it back now: not while it is a letter, or something else has the keys.
    undo: bool,
    /// The longest way to say how it is taken back ([`App::undo_key_of`]).
    take: &'a str,
}

impl HeldRow<'_> {
    /// The first form that fits a page `width` wide after a title of `title_w`: how wide that may
    /// be, what follows it, and whether the owner's words are all there.
    fn fit(&self, width: usize, title_w: usize) -> (usize, Vec<Span<'static>>, bool) {
        let undo = if self.undo { " · u undo" } else { "" };
        /// The least of a title beside it, where nothing else is left to give.
        const TITLE_MIN: usize = 8;
        let n = |s: &str| s.width();
        let room = width.saturating_sub(title_w + 5);
        let short = self.tail.replacen("sends in ", "in ", 1);
        // The mark whole, else in its short form.
        let whole = self.asks.pieces(NAME_MOST, false);
        let brief = self.asks.pieces(NAME_MOST, true);
        let wide = |acts: &[(String, bool)], after: &str| {
            let dots = acts.len().saturating_sub(1) * 3;
            acts.iter().map(|(t, _)| n(t)).sum::<usize>() + dots + 3 + n(after)
        };
        let spans =
            |words: Option<&str>, acts: Vec<(String, bool)>, tail: &str, key: &str, kept: &str| {
                let grey = Style::new().fg(GREY);
                let mut out = Vec::new();
                if let Some(words) = words {
                    out.push(Span::styled("you said \"", grey));
                    out.push(Span::raw(words.to_owned()));
                    let images = hidden_images(self.words, words);
                    out.push(Span::styled(format!("\"{images} · "), grey));
                }
                out.extend(act_spans(acts));
                out.push(Span::styled(format!(" · {tail}"), grey));
                if !key.is_empty() {
                    out.extend(undo_key(key));
                }
                out.push(Span::styled(kept.to_owned(), Style::new().fg(AMBER)));
                out
            };
        for kept in [self.kept, ""] {
            let said = n("you said \"\" · ");
            // Where `esc` comes first, how to take it back goes before the longer mark.
            let first = [&whole, &brief]
                .into_iter()
                .map(|a| (a, self.tail, self.take));
            let forms = first.filter(|_| !self.undo).map(|f| vec![f]);
            let rest = [&whole, &brief].map(|acts| {
                let tails = [(self.tail, self.take), (self.tail, undo), (&*short, undo)];
                tails.map(|(tail, key)| (acts, tail, key)).to_vec()
            });
            for (acts, tail, key) in forms.chain(rest).flatten() {
                let after = format!("{tail}{key}{kept}");
                if said + n(self.words) + wide(acts, &after) <= room {
                    let out = spans(Some(self.words), acts.clone(), tail, key, kept);
                    return (title_w, out, true);
                }
            }
            let after = format!("{short}{undo}{kept}");
            let left = room.saturating_sub(said + wide(&brief, &after));
            let images = hidden_images(self.words, &cut_cols(self.words, left)).width();
            let left = left.saturating_sub(images);
            if left >= NAME_MIN {
                let words = cut_cols(self.words, left);
                return (
                    title_w,
                    spans(Some(&words), brief, &short, undo, kept),
                    false,
                );
            }
            for acts in [&whole, &brief] {
                for tail in [self.tail, &short] {
                    if wide(acts, &format!("{tail}{undo}{kept}")) <= room {
                        return (title_w, spans(None, acts.clone(), tail, undo, kept), false);
                    }
                }
            }
            // To the last column, before more of a name goes.
            for max in (NAME_MIN..NAME_MOST).rev() {
                let acts = self.asks.pieces(max, true);
                if wide(&acts, &after) <= room + 1 {
                    return (title_w, spans(None, acts, &short, undo, kept), false);
                }
            }
        }
        // The title gives way, then the lesser of what it does.
        let short = short.replace("waits for the move", "moving");
        let short = short.trim_start_matches(WITH_ITS);
        let after = format!("{short}{undo}");
        let most = width.saturating_sub(4);
        // On the narrowest screens the title goes further, then the warning, then all but the mark.
        let one = |warns| self.asks.weightiest(NAME_MIN, warns);
        let mut last = one(false);
        last.drain(..last.len() - 1);
        let forms = [
            (self.asks.pieces(NAME_MIN, true), TITLE_MIN),
            (one(true), TITLE_MIN / 2),
            (one(false), TITLE_MIN / 2),
            (last, 0),
        ];
        let fits = |(acts, title): &(Vec<_>, usize)| wide(acts, &after) + title <= most;
        let at = forms.iter().position(fits).unwrap_or(forms.len() - 1);
        let (acts, _) = forms.into_iter().nth(at).unwrap_or_default();
        let title = most.saturating_sub(wide(&acts, &after)).min(title_w);
        (title, spans(None, acts, short, undo, ""), false)
    }
}

/// How wide a page is on a screen of `width`.
pub(super) fn page_width(width: usize) -> usize {
    if width >= SIDE_FROM {
        PAGE_WIDTH
    } else {
        width.min(CARD_WIDTH)
    }
}

/// How long item `i` has waited, after that it is about to be read again.
fn waited(i: &AItem, now_ms: u64) -> String {
    let when = age(now_ms, Some(i.created_at));
    if i.reread {
        format!("reading again · {when}")
    } else {
        when
    }
}

/// `needs` in `room` characters. Where that is only the beginning of what `i` asks in a long sentence, or in
/// none, it is the end of it.
fn row_line(i: &AItem, needs: String, room: usize) -> String {
    let dialog = i.brief.as_deref().map_or(&[][..], |b| &b.dialog);
    let [q] = dialog else {
        return clip(&needs, room);
    };
    let begins = needs.trim_end_matches(['…', '.', ' ']);
    let ask = one_line(&once("asking", &[&q.question], || asking(&q.question)).ask);
    if begins.is_empty() || ask.len() <= needs.len() || !ask.starts_with(begins) {
        return clip(&needs, room);
    }
    let from = ask.chars().count().saturating_sub(room.saturating_sub(1));
    let end: String = ask.chars().skip(from).collect();
    let end = end.split_once(' ').map_or(end.as_str(), |(_, rest)| rest);
    format!("…{end}")
}

/// How the project's sessions stand and its open pull requests, a line each.
fn page_facts(d: &mut Drawn, h: &Has, edge: usize) {
    let grey = Style::new().fg(GREY);
    let t = h.tally();
    let fact = |l: &str, text: String| {
        Line::styled(
            format!(" {}{}", pad(l, 10), clip(&text, edge.saturating_sub(11))),
            grey,
        )
    };
    let mut said: Vec<String> = Vec::new();
    for (n, one, many) in [
        (t.waits, "waits on you", "wait on you"),
        (t.unpicked, "not picked up yet", "not picked up yet"),
        (t.working, "working", "working"),
        (t.idle, "idle", "idle"),
        (t.scheduled, "scheduled", "scheduled"),
        (t.done, "done", "done"),
    ] {
        if n > 0 {
            said.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    }
    let sessions = if t.total == 0 {
        "none online".to_owned()
    } else {
        format!("{}: {}", t.total, said.join(" · "))
    };
    d.line(fact("Sessions", sessions), None);
    let mut prs: Vec<PrInfo> = Vec::new();
    for s in &h.sessions {
        for pr in Open::of(s).prs {
            if !prs.iter().any(|x| x.url == pr.url) {
                prs.push(pr);
            }
        }
    }
    prs.sort_by_key(|p| p.number);
    if !prs.is_empty() {
        let text: Vec<String> = prs
            .iter()
            .map(|p| match checks_short(p) {
                Some(c) if !is_draft(p) => format!("#{} {}, {c}", p.number, pr_state(p)),
                _ => format!("#{} {}", p.number, pr_state(p)),
            })
            .collect();
        d.line(fact("PRs", fit_parts(&text, edge.saturating_sub(11))), None);
    }
}

/// `keys` joined in `room` columns: those that go soonest left out first.
pub(super) fn fit_keys(mut keys: Vec<(String, u8)>, room: usize) -> String {
    loop {
        let text = keys
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        if text.width() <= room {
            return text;
        }
        let soonest = keys.iter().map(|(_, d)| *d).max().unwrap_or(0);
        if soonest == 0 {
            // None is cut in two: the first stays (what `enter` does, where it does something),
            // and so do the last (how to leave).
            match keys.len() {
                0 | 1 => return cut_cols(&text, room),
                2 | 3 => keys.truncate(keys.len() - 1),
                _ => drop(keys.remove(1)),
            }
            continue;
        }
        keys.retain(|(_, d)| *d != soonest);
    }
}

/// The key in a footer that takes up words which were queued and don't go.
const TAKES: &str = "space take them up again";

/// The key in a footer that takes back what is held.
pub(super) const TAKE: &str = "u take back";

/// The column what a session says starts at, after its name.
const SAID_AT: usize = 4 + 34;

/// The owner's words `text` after their label, whole: past [`parts::SAY_MOST`] lines how many more
/// there are.
fn said_lines(text: &str, edge: usize) -> Vec<Line<'static>> {
    let grey = Style::new().fg(GREY);
    let room = edge.saturating_sub(INDENT + LABEL).max(8);
    let all: Vec<String> = (text.lines()).flat_map(|l| super::wrap(l, room)).collect();
    let left = all.len().saturating_sub(parts::SAY_MOST);
    let lead = |n: usize| {
        let label = if n == 0 { "you said" } else { "" };
        Span::styled(format!("{}{}", " ".repeat(INDENT), pad(label, LABEL)), grey)
    };
    let mut out: Vec<Line<'static>> = (all.into_iter().take(parts::SAY_MOST).enumerate())
        .map(|(n, l)| Line::from(vec![lead(n), Span::raw(l)]))
        .collect();
    if left > 0 {
        let s = if left == 1 { "" } else { "s" };
        let text = Span::styled(format!("↓ {left} line{s}"), grey);
        out.push(Line::from(vec![lead(1), text]));
    }
    out
}

/// `text` in at most `max` columns, cut after a whole word.
fn clip_cols(text: &str, max: usize) -> String {
    let fits = |t: &String| t.width() <= max;
    let all = Some(text.to_owned()).filter(fits);
    let cut = || (0..=max).rev().map(|n| clip(text, n)).find(fits);
    all.or_else(cut).unwrap_or_default()
}

/// `text` filled up to `to` columns.
fn pad_cols(text: &str, to: usize) -> String {
    format!("{text}{}", " ".repeat(to.saturating_sub(text.width())))
}

/// `spans` in at most `room` columns.
fn cut_spans(spans: Vec<Span<'static>>, room: usize) -> Vec<Span<'static>> {
    if spans.iter().map(Span::width).sum::<usize>() <= room {
        return spans;
    }
    let mut left = room;
    let mut out = Vec::new();
    for s in spans {
        let n = s.width();
        // Whole only where the mark that it is cut fits after it.
        if n < left {
            left -= n;
            out.push(s);
            continue;
        }
        out.push(Span::styled(
            clip_cols(&format!("{}  ", s.content), left),
            s.style,
        ));
        break;
    }
    out
}

/// A session's row: its name, then `rest`.
fn session_line(name: &str, selected: bool, rest: Vec<Span<'static>>) -> Line<'static> {
    let lavender = Style::new().fg(LAVENDER);
    let mut spans = vec![
        Span::styled(if selected { "❯   " } else { "    " }, lavender),
        Span::styled(
            pad_cols(&clip_cols(&one_line(name), 32), 34),
            if selected { lavender } else { Style::new() },
        ),
    ];
    spans.extend(rest);
    Line::from(spans)
}

/// `parts` in at most `max` characters, a dot between them; those that don't fit are counted.
fn fit_parts(parts: &[String], max: usize) -> String {
    let all = parts.join(" · ");
    if all.chars().count() <= max {
        return all;
    }
    (1..parts.len())
        .rev()
        .map(|n| format!("{} · {} more", parts[..n].join(" · "), parts.len() - n))
        .find(|t| t.chars().count() <= max)
        .unwrap_or_else(|| clip(&all, max))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::view::assistant::asks::Act;

    /// However much it does, and at every width, the row is one line with the weightiest of it, the
    /// countdown and `u`.
    #[test]
    fn a_held_row_never_loses_what_it_does() {
        let act = |text: &str, lasts: bool| Act {
            text: text.into(),
            sure: true,
            asked: false,
            lasts,
        };
        let named = |text: &str, asked: bool| Act {
            sure: false,
            asked,
            ..act(text, false)
        };
        let long = "Quarterly backups of the old EU bucket";
        let all = [
            act("merges #5120", false),
            named("dropping a database", true),
            named("a migration", false),
            named("a deploy", true),
            act(&format!("deletes \"{long}\""), true),
            act(&format!("turns \"{long}\" off for good"), true),
            act("takes out a subscription", true),
        ];
        for from in 0..all.len() {
            for to in from + 1..=all.len() {
                for (mark, width) in [false, true]
                    .into_iter()
                    .flat_map(|m| (60..=118).map(move |w| (m, w)))
                {
                    let marks = mark.then(|| "spends money".to_owned());
                    let asks = Asks {
                        marks: marks.into_iter().collect(),
                        acts: all[from..to].to_vec(),
                    };
                    for tail in ["sends in 5s", "waits for the move"] {
                        let row = HeldRow {
                            words: "Yes, all of it, but keep the newest of each",
                            asks: &asks,
                            tail,
                            kept: " · 1 kept, not sent",
                            undo: true,
                            take: " · u undo",
                        };
                        let (title, spans, _) = row.fit(width, 24);
                        let line: String = spans.iter().map(|s| s.content.as_ref()).collect();
                        let at = format!("{width}: {title} {line}");
                        assert!(
                            (title >= 8 || width < 80 || mark)
                                && 4 + title + line.chars().count() <= width,
                            "{at}"
                        );
                        let short = tail
                            .trim_start_matches("sends ")
                            .trim_start_matches("waits ");
                        assert!(
                            line.contains(short) || line.contains(" · moving · "),
                            "{at}"
                        );
                        assert!(line.contains(" · u "), "{at}");
                        let lasts = asks.acts.iter().any(|a| a.lasts);
                        assert!(
                            !lasts || mark || width < 80 || line.contains("can't be undone: "),
                            "{at}"
                        );
                        assert_eq!(line.contains("spends money"), mark, "{at}");
                    }
                }
            }
        }
    }

    #[test]
    fn pull_requests_that_dont_fit_are_counted() {
        let prs: Vec<String> = ["#1 draft", "#2 open", "#3 open", "#4 open"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            fit_parts(&prs, 80),
            "#1 draft · #2 open · #3 open · #4 open"
        );
        assert_eq!(
            fit_parts(&prs, 38),
            "#1 draft · #2 open · #3 open · #4 open"
        );
        assert_eq!(fit_parts(&prs, 37), "#1 draft · #2 open · #3 open · 1 more");
        assert_eq!(fit_parts(&prs, 30), "#1 draft · #2 open · 2 more");
        assert_eq!(fit_parts(&prs, 6), "#1…");
        assert_eq!(fit_parts(&[], 6), "");
    }
}
