//! A project's page: where it stands, then every decision of every session in it, one under
//! the other. The one under the cursor is open and is the item card drawn small: its brief, its
//! picks, its agree key and its risk check are the card's own ([`Card`] with `full` off).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::brief::{self, Brief, Rec};
use super::home::{
    clip, decisions, ends, first_sentence, project_name, real_risk, Drawn, Has, Key, WIDE,
};
use super::parts::{self, Picks};
use super::rich::{CardLines, Linker};
use super::sends::{Answered, Way, Words};
use super::{
    answer_key, asked, card_said, card_said_at, checks_short, clock, is_a_pick, is_draft,
    item_peek, message_lines, one_line, option_label, pr_state, reviewable, row_parts,
    sent_and_open, AItem, Card, Confirm, Open, Sel, Source, State, AGREE_AFTER, CARD_RECENT,
    CARD_WIDTH, DISPLACED_FOR, OWN_MOVE_FOR, REPEAT_GAP, SENT_KINDS,
};
use crate::fleet::proto::{FleetSession, PrInfo};
use crate::fleet::view::app::{Action, App};
use crate::fleet::view::model::{age, pad, summary, truncate};
use crate::fleet::view::ui::{safe_url, AMBER, DARK_GREY, GREY, LAVENDER, RED};

/// From this width the page keeps its left [`PAGE_WIDTH`] columns and shows what the open
/// decision's session said on the right.
pub(super) const SIDE_FROM: usize = 158;
/// The page's width beside that.
pub(super) const PAGE_WIDTH: usize = 118;
/// Where a decision's own lines start, and its text after their labels.
const INDENT: usize = 4;
const LABEL: usize = 11;
/// The lines a decision's `Going on` takes at most.
const GOING_ON: usize = 3;
/// A page this short, or a narrow one, gives up its facts before it scrolls.
const SHORT: usize = 22;

/// A section under the decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    Working,
    ToCheck,
    Handled,
}

const SECTIONS: [Section; 3] = [Section::Working, Section::ToCheck, Section::Handled];

/// An open project page.
#[derive(Clone, Debug)]
pub(super) struct Page {
    pub profile: String,
    pub project: String,
    /// The decisions in the order they show: fixed when the page opened, new ones last.
    pub order: Vec<i64>,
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
    /// What was read of each decision's session, for coming back to it.
    read: HashMap<i64, Card>,
    /// `tab` and `enter` are dropped until then: after the page opened or the cursor moved on
    /// by itself, so a key meant for what was there never acts on what came. A dropped one puts
    /// it off a little ([`REPEAT_GAP`]), so a key that is held down never gets through and one
    /// pressed again does.
    quiet: Instant,
    /// The same for a `tab`, which only fills the line: after the owner's own answer a short
    /// pause is enough, since it can't send. A held key never makes one.
    quiet_tab: Instant,
    /// The same for the keys that act at once on what the cursor is on, after it moved on by
    /// itself; moving it ends the wait.
    displaced: Option<Instant>,
    /// Lines of a decision taller than the screen that are scrolled off.
    scroll: usize,
}

/// How a decision of the page stands.
enum Stand<'a> {
    Open,
    Answered(&'a Answered),
    /// Its answer came back.
    Returned,
    /// `x` took it off the list.
    Off,
    /// The assistant answered it.
    Theirs,
    /// Resolved without an answer from here.
    Gone,
}

/// A block of the page: a decision, a row, or a line.
struct Block {
    sel: Option<Sel>,
    out: CardLines,
    /// A blank line above it, where there is room for them.
    gap: bool,
    /// Lines of it that stay on screen when it is taller than that.
    keep: Option<(usize, usize)>,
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

    /// Whether a paste would start the writing: on a card or a decision, no note being typed.
    pub fn pasting_starts(&self) -> bool {
        self.card.is_some() && self.compose.is_none() && self.confirm.is_none()
    }

    /// Whether the project page (not a card over it) is on screen.
    pub fn on_page(&self) -> bool {
        self.page.is_some() && !self.card_open()
    }

    /// The words on the line that came back for the decision they are on, as they came back.
    fn returned_on_line(&self) -> bool {
        self.card.as_ref().is_some_and(|c| {
            self.returned
                .get(&c.id)
                .is_some_and(|r| r.words.text == self.draft.text)
        })
    }

    /// The card stops writing.
    pub(super) fn card_reads(&mut self) {
        if let Some(c) = self.card.as_mut() {
            c.typing = false;
        }
    }
}

impl App {
    /// The page's project, as its key.
    fn page_key_of(&self) -> Option<Key> {
        let p = self.assistant.page.as_ref()?;
        Some((p.profile.clone(), p.project.clone()))
    }

    /// The decisions of `h` as a page opens with them: an answer ready first, then those with a
    /// guess, then the rest; in each the longest waiting first.
    pub(super) fn assistant_page_order<'a>(&self, h: &Has<'a>, now_ms: u64) -> Vec<&'a AItem> {
        let mut all: Vec<(u8, &'a AItem)> = h
            .decisions
            .iter()
            .map(|i| {
                let b = self.assistant_brief_of(i, None, now_ms);
                let at = match (b.ready(), b.guesses()) {
                    (true, _) => 0,
                    (_, true) => 1,
                    _ => 2,
                };
                (at, *i)
            })
            .collect();
        all.sort_by_key(|(at, i)| (*at, i.created_at, i.id));
        all.into_iter().map(|(_, i)| i).collect()
    }

    /// What a decision is called: its topic, else what it needs of the owner, or what its session left open.
    pub(super) fn assistant_title(&self, i: &AItem, now_ms: u64) -> String {
        if SENT_KINDS.contains(&i.kind.as_str()) {
            return row_parts(i, None, None).0;
        }
        let b = self.assistant_brief_of(i, None, now_ms);
        if let Some(t) = b.topic {
            return t;
        }
        if b.needs.starts_with("Nothing") {
            return row_parts(i, self.assistant_open_of(i).as_ref(), None).0;
        }
        without_options(&b.needs).to_owned()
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
        let mine = st
            .answered
            .iter()
            .filter(|a| a.way == Way::Sending)
            .map(|a| &a.item)
            .chain(st.returned.values().map(|r| &r.item));
        for i in mine.filter(|i| here(i)) {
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
            read: HashMap::new(),
            quiet: now + AGREE_AFTER,
            quiet_tab: now + AGREE_AFTER,
            displaced: None,
            scroll: 0,
        });
        self.help = false;
        // A hint of the first screen is done with; the page's footer says what goes here.
        if self.status.as_ref().is_some_and(|s| !s.error) {
            self.status = None;
        }
        self.page_sync(now);
        if let Some(p) = &mut self.assistant.page {
            p.came.clear();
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
        st.page = None;
        st.card = None;
        st.draft.clear();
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
        let before = p.order.len();
        for i in listed {
            if !p.order.contains(&i.id) {
                p.order.push(i.id);
                p.came.insert(i.id);
            }
            p.items.insert(i.id, i);
        }
        // The rest of its lines, where their item is listed elsewhere now.
        for i in ov
            .iter()
            .flat_map(|ov| ov.needs_you.iter().chain(&ov.to_check).chain(&ov.handled))
        {
            if p.order.contains(&i.id) || p.cursor == Some(Sel::Item(i.id)) {
                p.items.insert(i.id, i.clone());
            }
        }
        let came: Vec<i64> = p.order.iter().skip(before).copied().collect();
        let cursor = p.cursor.clone();
        let mut gone = cursor
            .as_ref()
            .is_some_and(|c| !self.page_stops().contains(c));
        // Something is being written or read about it: it stays, as a line that says it is
        // gone, and the words with it.
        let st = &mut self.assistant;
        let busy = !st.draft.is_empty()
            || st.writing()
            || st.card_open()
            || st.composing()
            || st.confirming();
        if let (true, Some(Sel::Item(id)), Some(p)) = (gone && busy, &cursor, st.page.as_mut()) {
            p.order.push(*id);
            gone = false;
        }
        // Nothing was left, and something came.
        let st = &self.assistant;
        let idle = st.draft.is_empty() && !st.writing() && !st.card_open();
        let first = !came.is_empty() && self.page_open_ids().iter().all(|id| came.contains(id));
        if gone || (idle && first) {
            self.page_advance(None, now);
            self.page_displaced(now);
        }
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
            Stand::Open => true,
            Stand::Returned => self
                .assistant
                .listed(*id)
                .is_some_and(|i| i.resolution.is_none()),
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
            Section::Working => h
                .sessions
                .iter()
                .filter(|s| {
                    super::super::model::state_group(&s.info) == super::super::model::Group::Working
                        && !h
                            .decisions
                            .iter()
                            .any(|i| i.session_id == s.info.session_id)
                })
                .map(|s| Sel::Session(s.info.session_id.clone()))
                .collect(),
        }
    }

    /// Where the cursor can rest, in the order they show.
    fn page_stops(&self) -> Vec<Sel> {
        let Some(p) = &self.assistant.page else {
            return Vec::new();
        };
        let mut out: Vec<Sel> = p.order.iter().map(|id| Sel::Item(*id)).collect();
        for s in SECTIONS {
            let rows = self.page_section(s);
            if rows.is_empty() {
                continue;
            }
            out.push(Sel::Section(s));
            if p.open.contains(&s) {
                out.extend(rows);
            }
        }
        out
    }

    /// The item under the page's cursor, as the lists have it or as last seen.
    fn page_item(&self, id: i64) -> Option<AItem> {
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

    /// Put the cursor on `sel`. The line holds what came back for it, else nothing. `landed`:
    /// it moved by itself just now, so `tab` and `enter` wait, and words that came back wait
    /// for `tab`: they are never one held key away from going again.
    /// `landed`: when it lands there by itself; `None` for a move of the owner's own, which ends
    /// the wait of the keys that act at once.
    fn page_land(&mut self, sel: Option<Sel>, landed: Option<Instant>) {
        let st = &mut self.assistant;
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
            let listed = st.overview.iter().flat_map(|ov| {
                ov.needs_you
                    .iter()
                    .chain(&ov.to_check)
                    .chain(&ov.handled)
                    .find(|i| i.id == *id)
            });
            p.items.extend(listed.map(|i| (*id, i.clone())));
        }
        p.cursor.clone_from(&sel);
        p.scroll = 0;
        if let Some(mut old) = st.card.take() {
            old.typing = false;
            old.agreed = None;
            old.agreed_confirm = None;
            old.picks = Picks::default();
            old.scroll = 0;
            old.full = false;
            p.read.insert(old.id, old);
        }
        st.draft.clear();
        let Some(Sel::Item(id)) = sel else {
            return;
        };
        let mut card = p.read.remove(&id).unwrap_or_else(|| Card::new(id, false));
        card.full = false;
        card.opened = landed;
        card.since = Instant::now();
        st.card = Some(card);
        if landed.is_none() {
            self.page_words_back();
        }
    }

    /// The words that came back for the open decision go on its line, with what the card's risk
    /// check knew of them. Whether there were any.
    fn page_words_back(&mut self) -> bool {
        let st = &mut self.assistant;
        let Some(card) = st.card.as_mut() else {
            return false;
        };
        let Some(r) = st.returned.get(&card.id) else {
            return false;
        };
        st.draft.set(&r.words.text);
        card.agreed.clone_from(&r.words.agreed);
        card.agreed_confirm.clone_from(&r.words.agreed_confirm);
        card.picks = r.words.picks.clone().done();
        true
    }

    /// The words that came back for the open decision and wait for `tab`.
    pub(super) fn page_waiting_words(&self) -> Option<&str> {
        let st = &self.assistant;
        let id = st.card.as_ref().filter(|c| !c.full)?.id;
        let r = st.returned.get(&id).filter(|_| st.draft.is_empty())?;
        Some(r.words.text.as_str())
    }

    /// The cursor moved on by itself: keys that act at once wait.
    fn page_displaced(&mut self, now: Instant) {
        if let Some(p) = self.assistant.page.as_mut() {
            p.displaced = Some(now + DISPLACED_FOR);
        }
    }

    /// The cursor moved on because of what the owner did: a shorter wait, for `enter` too, and
    /// for `tab` only a pause.
    fn page_moved_on(&mut self, now: Instant) {
        if let Some(p) = self.assistant.page.as_mut() {
            p.quiet = now + OWN_MOVE_FOR;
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
            .or(id.filter(|_| at.is_some()));
        self.page_land(next.map(Sel::Item), Some(now));
        if id.is_some() {
            self.page_moved_on(now);
        }
    }

    /// Whether the line holds words of the owner's own: never dropped by a move.
    fn own_words(&self) -> bool {
        let st = &self.assistant;
        if st.draft.is_empty() || st.returned_on_line() {
            return false;
        }
        !self.supplied()
    }

    /// Whether the line holds a reply the card put there (agreed, or picked), unchanged.
    fn supplied(&self) -> bool {
        let st = &self.assistant;
        let Some(card) = &st.card else {
            return false;
        };
        let draft = st.draft.text.as_str();
        if draft.is_empty() {
            return false;
        }
        if card.agreed_on(draft) {
            return true;
        }
        let Some(i) = st.card_item() else {
            return false;
        };
        let b = self.card_brief().map(|(_, b)| b);
        is_a_pick(&i, card.peek.as_ref(), draft)
            || st
                .card_picks(&i, self.assistant_open_of(&i).as_ref(), b.as_ref())
                .0
                .iter()
                .any(|a| answer_key(a) == answer_key(draft))
    }

    /// Stop for words of the owner's own on the line; says how to go on. Whether it stopped.
    fn page_words_first(&mut self, now: Instant) -> bool {
        let own = self.own_words();
        if own {
            self.set_status("enter to send or esc to clear first", false, now);
        }
        own
    }

    /// `↑`, `↓` and the wheel.
    pub(super) fn page_move(&mut self, delta: isize, now: Instant) {
        if self.page_words_first(now) {
            return;
        }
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

    /// The wheel: it never takes a reply off the line, nor says anything.
    pub(super) fn page_wheel(&mut self, delta: isize, now: Instant) {
        let st = &self.assistant;
        let busy = st.confirm.is_some() || st.picker.is_some() || st.compose.is_some();
        if busy || (!st.draft.is_empty() && !st.returned_on_line()) {
            return;
        }
        self.page_move(delta, now);
    }

    /// `pgup` and `pgdn`: through a decision taller than the screen, else several rows on.
    fn page_page(&mut self, down: bool, now: Instant) {
        let over = self
            .assistant_page(self.width as usize, self.page + 1, self.wall_ms(), now)
            .over;
        let step = self.page.max(1);
        if let Some(p) = self.assistant.page.as_mut().filter(|_| over > 0) {
            if down && p.scroll < over {
                p.scroll = (p.scroll + step).min(over);
                return;
            }
            if !down && p.scroll > 0 {
                p.scroll = p.scroll.saturating_sub(step);
                return;
            }
        }
        self.page_move(if down { 5 } else { -5 }, now);
    }

    /// An answer came back to a decision of the page. The cursor and the reply line stay as
    /// they are, but where the cursor is on that decision (or nowhere) with an empty line.
    pub(super) fn page_came_back(&mut self, id: i64, now: Instant) {
        let st = &self.assistant;
        let cursor = st.page.as_ref().and_then(|p| p.cursor.clone());
        let idle = st.draft.is_empty() && !st.writing() && !st.confirming();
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
        if !at && self.page_words_first(now) {
            return;
        }
        if let Sel::Section(s) = sel {
            self.page_toggle(s);
        }
        if !at {
            self.page_land(Some(sel), None);
        }
    }

    fn page_toggle(&mut self, s: Section) {
        if let Some(p) = self.assistant.page.as_mut() {
            if !p.open.remove(&s) {
                p.open.insert(s);
            }
        }
    }

    // -- the keys --

    /// Whether the page's line can be written on: it is a decision, or one already answered
    /// (more words for its session).
    pub fn page_can_write(&self) -> bool {
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return false;
        };
        match self.page_stand(id) {
            Stand::Open | Stand::Returned | Stand::Theirs => true,
            Stand::Answered(a) => matches!(a.way, Way::Sent { .. }),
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
        if self.assistant.writing() {
            return self.page_writing_key(key, now);
        }
        match key.code {
            KeyCode::Esc if self.help => self.help = false,
            KeyCode::Esc if !self.assistant.draft.is_empty() => self.page_clear_line(),
            KeyCode::Esc => self.close_page(),
            KeyCode::Left if key.modifiers.is_empty() => {
                if !self.page_words_first(now) {
                    self.close_page();
                }
            }
            KeyCode::Right if key.modifiers.is_empty() => return self.page_deeper(now),
            KeyCode::Up if key.modifiers.is_empty() => self.page_move(-1, now),
            KeyCode::Down if key.modifiers.is_empty() => self.page_move(1, now),
            KeyCode::PageUp => self.page_page(false, now),
            KeyCode::PageDown => self.page_page(true, now),
            KeyCode::Home => self.page_move(isize::MIN / 2, now),
            KeyCode::End => self.page_move(isize::MAX / 2, now),
            KeyCode::Backspace => self.part_back(),
            KeyCode::Tab => return self.page_agree(now),
            KeyCode::Enter => return self.page_send(now),
            KeyCode::Char(c) if !ctrl && !alt => return self.page_letter(c, now),
            _ => {}
        }
        Action::None
    }

    fn page_writing_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        if let Some(a) = self.newline_or_paste(key) {
            return a;
        }
        if self.arrow_in_text(key) {
            return Action::None;
        }
        match key.code {
            KeyCode::Esc => {
                // A reply the card put there comes back off the line; the owner's words stay.
                if self.supplied()
                    && !self.assistant.returned_on_line()
                    && !self.assistant.building()
                {
                    self.assistant.draft.clear();
                    if let Some(c) = self.assistant.card.as_mut() {
                        c.agreed = None;
                        c.agreed_confirm = None;
                    }
                }
                self.assistant.card_reads();
            }
            KeyCode::Tab => return self.page_agree(now),
            KeyCode::Enter => return self.page_send(now),
            KeyCode::Up if key.modifiers.is_empty() => self.page_move(-1, now),
            KeyCode::Down if key.modifiers.is_empty() => self.page_move(1, now),
            KeyCode::PageUp => self.page_page(false, now),
            KeyCode::PageDown => self.page_page(true, now),
            _ => return self.edit_key(key).unwrap_or(Action::None),
        }
        Action::None
    }

    /// Clear the line: words that came back are given up with it.
    pub(super) fn page_clear_line(&mut self) {
        let st = &mut self.assistant;
        if st.returned_on_line() {
            if let Some(id) = st.card.as_ref().map(|c| c.id) {
                st.returned.remove(&id);
            }
        }
        st.draft.clear();
        st.drop_picks();
        if let Some(c) = st.card.as_mut() {
            c.agreed = None;
            c.agreed_confirm = None;
        }
    }

    /// `→`: one step in. A section opens or closes, a decision shows its card, a working
    /// session opens.
    fn page_deeper(&mut self, now: Instant) -> Action {
        if self.page_words_first(now) {
            return Action::None;
        }
        match self.assistant.page.as_ref().and_then(|p| p.cursor.clone()) {
            Some(Sel::Section(s)) => self.page_toggle(s),
            Some(Sel::Session(id)) => return self.open_session(&id, now),
            Some(Sel::Item(id)) => {
                if self.assistant.listed(id).is_none() || self.assistant.answer_of(id).is_some() {
                    self.set_status("nothing left to read here: o opens the session", false, now);
                    return Action::None;
                }
                let st = &mut self.assistant;
                st.hurry();
                st.draft.clear();
                // The card reads its session again: the page's reading may be old.
                let mut card = Card::new(id, false);
                card.full = true;
                card.opened = Some(now);
                st.card = Some(card);
                self.help = false;
            }
            _ => {}
        }
        Action::None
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
            'p' | 'P' => self.set_status("← back first", false, now),
            'l' => return self.assistant_level(false, now),
            'L' => return self.assistant_level(true, now),
            'c' => return self.assistant_care(now),
            'u' => return self.page_undo(now),
            'o' => {
                if self.page_words_first(now) {
                    return Action::None;
                }
                let session = match cursor {
                    Some(Sel::Session(id)) => Some(id),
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
            ' ' | 'r' => {
                if self.page_can_write() {
                    if let Some(c) = self.assistant.card.as_mut() {
                        c.typing = true;
                    }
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

    fn page_no_write(&self) -> &'static str {
        match self.assistant.card.as_ref().map(|c| self.page_stand(c.id)) {
            Some(Stand::Answered(a)) if matches!(a.way, Way::Held { .. }) => {
                "u takes the answer back first"
            }
            Some(Stand::Answered(a)) if a.way == Way::Sending => "the answer is on its way",
            Some(Stand::Answered(_)) => "answered: space says more",
            Some(_) => "this one is no longer open",
            None => "pick a decision first",
        }
    }

    /// `u`: the newest held answer back on its line, else the last `x`, else undo a sent reply.
    fn page_undo(&mut self, now: Instant) -> Action {
        if self.assistant_holding() {
            if self.page_words_first(now) {
                return Action::None;
            }
            if let Some(a) = self.assistant_take_back() {
                let id = a.item.id;
                self.page_land(Some(Sel::Item(id)), None);
                let st = &mut self.assistant;
                st.draft.set(&a.words.text);
                if let Some(c) = st.card.as_mut() {
                    c.typing = a.words.picks.is_empty();
                    c.agreed = a.words.agreed;
                    c.agreed_confirm = a.words.agreed_confirm;
                    c.picks = a.words.picks.done();
                }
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
        self.assistant.returned.remove(&id);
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

    /// `tab`: agree with what the open decision recommends, as on its card. Never sends.
    fn page_agree(&mut self, now: Instant) -> Action {
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return Action::None;
        };
        if self.page_dropped(true, now) {
            return Action::None;
        }
        match self.page_stand(id) {
            Stand::Open | Stand::Theirs => {}
            Stand::Returned => {
                let back = self.assistant.draft.is_empty() && self.page_words_back();
                if back && !self.assistant.building() {
                    self.card_start_writing();
                }
                return Action::None;
            }
            _ => return Action::None,
        }
        // What isn't a reply is done at once.
        let acts = self
            .card_brief()
            .is_some_and(|(_, b)| !matches!(b.rec, Rec::Say(_) | Rec::NoLean(_) | Rec::Parts));
        if acts && self.page_guarded(now) {
            return Action::None;
        }
        let action = self.card_agree(now);
        // A `tab` that itself moved the cursor on: held down, it must not agree to the next.
        if self.assistant.card.as_ref().map(|c| c.id) != Some(id) {
            if let Some(p) = self.assistant.page.as_mut() {
                p.quiet_tab = p.quiet;
            }
        }
        action
    }

    /// `enter`: send the line, after its y/n where the card would ask one, and then held for
    /// a few seconds. With nothing left it goes to the next project. An empty line does nothing.
    fn page_send(&mut self, now: Instant) -> Action {
        if self.page_dropped(false, now) {
            return Action::None;
        }
        if self.part_unfinished(now) {
            return Action::None;
        }
        let text = self.assistant.draft.text.trim().to_owned();
        if text.is_empty() {
            if self.page_open_ids().is_empty() {
                // Leaving sends what is held: not by the key that gave it, held down.
                if self.page_guarded(now) {
                    return Action::None;
                }
                let next = self.page_key_of().and_then(|k| self.home_next(&k));
                if let Some(k) = next.filter(|_| !self.assistant.writing()) {
                    self.close_page();
                    self.open_page(k, now);
                }
                return Action::None;
            }
            let picks = self.page_pick_keys();
            let mut say: Vec<String> = Vec::new();
            if self.page_waiting_words().is_some() {
                say.push("tab puts your words back".into());
            } else if self.page_can_agree() {
                say.push("tab agrees".into());
            }
            say.extend(picks.map(|p| format!("{p} picks")));
            if self.page_can_write() {
                say.push("space writes".into());
            }
            self.set_status(say.join(" · "), false, now);
            return Action::None;
        }
        let Some(id) = self.assistant.card.as_ref().map(|c| c.id) else {
            return Action::None;
        };
        if let Stand::Answered(a) = self.page_stand(id) {
            // More words for a session already answered: the owner's own, so never screened.
            if matches!(a.way, Way::Sent { .. }) {
                let item = (*a.item).clone();
                self.page_hold(item, text, false, now);
            }
            return Action::None;
        }
        let returned = self.assistant.returned.get(&id).cloned();
        if let Some(r) = returned.as_ref().filter(|r| r.more) {
            self.page_hold((*r.item).clone(), text, false, now);
            return Action::None;
        }
        let Some(i) = self
            .assistant
            .card_item()
            .filter(|i| i.resolution.is_none())
        else {
            self.set_status(
                "no longer open, nothing sent: o opens the session, esc clears the words",
                true,
                now,
            );
            return Action::None;
        };
        let force = returned.as_ref().is_some_and(|r| r.force);
        let risk = self.card_send_risk(&i);
        if !force && risk.is_none() {
            self.page_hold(i, text, false, now);
            return Action::None;
        }
        let reason = returned.map(|r| r.reason).unwrap_or_default();
        self.assistant.confirm = Some(Confirm {
            id,
            label: i.name.clone(),
            text,
            // Sent past a refusal, a risk is still named.
            risk: match (risk, force) {
                (Some(r), true) => Some(format!("{reason}, {r}")),
                (r, _) => r,
            },
            reason,
            force,
            fingerprint: i.fingerprint,
        });
        Action::None
    }

    /// Hold an answer from the page, and go on.
    pub(super) fn page_hold(&mut self, item: AItem, text: String, force: bool, now: Instant) {
        let id = item.id;
        let words = self.card_words(text);
        if let Some(p) = self.assistant.page.as_mut() {
            // An answered row of a section keeps its line among the decisions.
            if !p.order.contains(&id) {
                p.order.push(id);
            }
            p.items.insert(id, item.clone());
        }
        self.assistant_give(item, words, force, true, now);
        self.page_advance(Some(id), now);
    }

    /// `text` with what the open card knows of it.
    pub(super) fn card_words(&self, text: String) -> Words {
        let card = self.assistant.card.as_ref();
        Words {
            agreed: card.and_then(|c| c.agreed.clone()).filter(|a| *a == text),
            agreed_confirm: card
                .filter(|c| c.agreed_on(&text))
                .and_then(|c| c.agreed_confirm.clone()),
            picks: card
                .filter(|c| c.agreed_on(&text))
                .map(|c| c.picks.clone())
                .unwrap_or_default(),
            text,
        }
    }

    // -- what the line and the footer say --

    fn page_can_agree(&self) -> bool {
        let st = &self.assistant;
        (st.draft.is_empty() || st.building())
            && st
                .card
                .as_ref()
                .is_some_and(|c| matches!(self.page_stand(c.id), Stand::Open | Stand::Theirs))
            && self.card_brief().is_some_and(|(_, b)| {
                let picks = st.card.as_ref().map(|c| &c.picks);
                let settled = picks.is_some_and(Picks::settled);
                !settled && b.acts(picks.map_or(0, |p| p.at))
            })
    }

    /// `1-3`, when numbers pick an answer here.
    fn page_pick_keys(&self) -> Option<String> {
        let id = self.assistant.card.as_ref()?.id;
        if !matches!(self.page_stand(id), Stand::Open | Stand::Returned) {
            return None;
        }
        let (i, b) = self.card_brief()?;
        if matches!(b.rec, Rec::Parts) {
            let picks = &self.assistant.card.as_ref()?.picks;
            if picks.settled() {
                return None;
            }
            let at = picks.at;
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

    /// What `enter` does with nothing left: the next project that needs the owner.
    fn page_next(&self) -> Option<String> {
        if !self.page_open_ids().is_empty() {
            return None;
        }
        let k = self.home_next(&self.page_key_of()?)?;
        Some(format!("enter next project: {}", project_name(&k.1)))
    }

    /// The page's footer: its keys, the least needed left out where they don't all fit.
    pub(super) fn page_footer(&self, width: usize) -> String {
        let st = &self.assistant;
        let wide = width >= WIDE;
        let Some(p) = &st.page else {
            return String::new();
        };
        // (the key, how soon it goes when there is no room: 0 stays)
        let mut keys: Vec<(String, u8)> = Vec::new();
        let mut add = |k: &str, drop: u8| keys.push((k.to_owned(), drop));
        let holding = self.assistant_holding();
        let next = self.page_next();
        if let Some(n) = &next {
            add(n, 0);
        }
        match &p.cursor {
            Some(Sel::Item(id)) => {
                let stand = self.page_stand(*id);
                let live = matches!(stand, Stand::Open | Stand::Returned | Stand::Theirs);
                let parts = if live {
                    self.part_keys(wide)
                } else {
                    Vec::new()
                };
                let asks = !parts.is_empty() && (st.draft.is_empty() || st.building());
                if asks {
                    let done = st.card.as_ref().is_some_and(|c| c.picks.full());
                    let has = if wide { "includes " } else { "" };
                    match self.guesses_on_line() {
                        0 => {}
                        1 => add(&format!("{has}1 guess"), 0),
                        n => add(&format!("{has}{n} guesses"), 0),
                    }
                    if done {
                        add("enter send", 0);
                    }
                    if self.page_waiting_words().is_some() {
                        add("tab your words", 0);
                    }
                    for k in &parts {
                        add(k, 0);
                    }
                    if !st.draft.is_empty() {
                        add("esc clear", 1);
                    }
                } else if !st.draft.is_empty() {
                    add("enter send", 0);
                    add("esc clear", 0);
                } else if live {
                    if self.page_waiting_words().is_some() {
                        add("tab your words", 0);
                    }
                    if self.page_can_agree() {
                        add("tab agree", 0);
                    }
                    if let Some(p) = self.page_pick_keys() {
                        add(&format!("{p} pick"), 0);
                    }
                }
                if live {
                    // Going back a question, clearing them and what to look at stay longest.
                    add("space write", if asks { 3 } else { 0 });
                    if let Some((i, b)) = self.card_brief() {
                        if let Some(p) = self.page_pr(&i, &b) {
                            if wide {
                                add(&format!("b PR #{}", p.number), 2);
                            } else {
                                add("b PR", 2);
                            }
                        }
                        if reviewable(&i) {
                            if sent_and_open(&i) {
                                add("u undo", 3);
                            } else {
                                add("k right", 3);
                            }
                            add("w wrong", 3);
                        }
                    }
                    add("→ card", if asks { 4 } else { 1 });
                } else if self.page_can_write() {
                    add("↑↓ move", 1);
                    add("space say more", 0);
                }
                let asks = live && !self.part_keys(wide).is_empty();
                if wide || !live {
                    add("o session", if asks { 5 } else { 3 });
                }
                if holding {
                    add("u take back", 0);
                }
                if live && wide && !matches!(stand, Stand::Theirs) {
                    add("x off the list", if asks { 6 } else { 4 });
                }
            }
            Some(Sel::Section(_)) => {
                add("→ show / hide", 0);
                add("↑↓ move", 1);
                add("l level", 2);
                add("c care", 3);
            }
            Some(Sel::Session(_)) => {
                add("→ session", 0);
                add("↑↓ move", 1);
            }
            _ => add("↑↓ move", 0),
        }
        if holding && !matches!(p.cursor, Some(Sel::Item(_))) {
            add("u take back", 0);
        }
        add("← back", 0);
        add(if wide { "? keys" } else { "?" }, 0);
        fit_keys(keys, width.saturating_sub(3))
    }

    /// The reply line while it is empty, when there is nothing to agree to: the page's own
    /// lines say what the keys do.
    pub(super) fn page_placeholder(&self) -> String {
        match &self.assistant.confirm {
            Some(c) => one_line(&c.text),
            None => String::new(),
        }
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
        let width = if width >= SIDE_FROM {
            PAGE_WIDTH
        } else {
            width.min(CARD_WIDTH)
        };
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

        // As much as fits: closed decisions on two lines with room between them, then on one
        // each, then (a short or narrow screen) without the facts; past that it scrolls.
        let least = if !wide || height < SHORT { 2 } else { 1 };
        let mut blocks = Vec::new();
        // The two lines of each without the room between them come before one line each.
        // Of the two lines on where the project stands, what moves goes before the decisions lose
        // theirs, and where it stands before one is out of sight.
        let forms = [
            (0, true, 2),
            (0, false, 2),
            (0, false, 1),
            (1, true, 1),
            (1, true, 0),
            (2, true, 0),
        ];
        for (form, airy, lines) in forms {
            if form > least || (form == 0 && !wide) {
                continue;
            }
            d = Drawn::default();
            self.page_head(&mut d, h, width, (form, lines), now_ms);
            blocks = self.page_blocks(width, form, now_ms, now);
            if !airy {
                let decision = |b: &Block| matches!(b.sel, Some(Sel::Item(_)));
                for b in blocks.iter_mut().filter(|b| decision(b)) {
                    b.gap = false;
                }
            }
            let tall: usize = blocks
                .iter()
                .enumerate()
                .map(|(n, b)| b.out.len() + usize::from(b.gap && n > 0))
                .sum();
            if d.out.len() + tall <= height {
                for (n, b) in blocks.into_iter().enumerate() {
                    if b.gap && n > 0 {
                        d.line(Line::raw(""), None);
                    }
                    d.block(b.out, b.sel.as_ref());
                }
                return d;
            }
        }
        // Whole decisions around the cursor, a row for what is below and one for what is above,
        // when there is any.
        let room = height.saturating_sub(d.out.len() + 1).max(1);
        let at = blocks
            .iter()
            .position(|b| b.sel.is_some() && b.sel == p.cursor)
            .unwrap_or(0);
        let tall = |b: &[Block]| b.iter().map(|b| b.out.len()).sum::<usize>();
        let less = room.saturating_sub(1).max(1);
        let long = blocks.get(at).map_or(0, |b| b.out.len());
        let top = tall(&blocks[..=at]) <= room || (at == 0 && p.scroll == 0);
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
        let mut scroll = p.scroll.min(over);
        // Not scrolled by the owner: the question the keys answer is in sight.
        if let (0, Some((_, end))) = (scroll, blocks.get(at).and_then(|b| b.keep)) {
            scroll = end.saturating_sub(less).min(over);
        }
        let above = count(&blocks[..from]);
        if above > 0 {
            d.line(mark(format!("↑ {above} above")), None);
        } else if scroll > 0 {
            d.line(mark("↑ more".into()), None);
        }
        let below = count(&blocks[to..]);
        let more = to < blocks.len();
        for mut b in blocks.drain(from..to) {
            if over > 0 {
                b.out.lines = b.out.lines.into_iter().skip(scroll).take(room).collect();
                b.out.links.retain_mut(|l| {
                    let keep = l.line >= scroll && l.line < scroll + room;
                    l.line = l.line.saturating_sub(scroll);
                    keep
                });
            }
            d.block(b.out, b.sel.as_ref());
        }
        d.over = over;
        if below > 0 {
            d.line(mark(format!("↓ {below} below")), None);
        } else if more || scroll < over {
            d.line(mark("↓ more".into()), None);
        }
        d
    }

    /// The title, the facts (or the first `lines` of where the project stands) and the heading of
    /// the decisions.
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
        let answered = p
            .order
            .iter()
            .filter(|id| matches!(self.page_stand(**id), Stand::Answered(_)))
            .count();
        let name = project_name(&p.project);
        let mut left = Vec::new();
        let sep = || Span::styled(" · ", grey);
        if !open.is_empty() {
            let mut n = if !wide && answered > 0 {
                open.len().to_string()
            } else {
                decisions(open.len())
            };
            if answered > 0 {
                n.push_str(" left");
            }
            left.extend([sep(), Span::styled(n, amber)]);
        } else {
            let t = if answered > 0 {
                "nothing left"
            } else {
                "nothing needs you"
            };
            left.push(Span::styled(format!(" · {t}"), grey));
        }
        if answered > 0 {
            left.push(Span::styled(format!(" · {answered} answered"), grey));
        } else {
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
        let new = open.iter().filter(|id| p.came.contains(id)).count();
        if new > 0 {
            left.push(Span::styled(format!(" · {new} new"), grey));
        }
        let back = p
            .order
            .iter()
            .filter(|id| self.assistant.returned.contains_key(id))
            .count();
        if back > 0 {
            left.extend([sep(), Span::styled(format!("{back} not sent"), amber)]);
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
            .min();
        if oldest.is_some() {
            right.push(format!("oldest {}", age(now_ms, oldest)));
        }
        let right = right.join(" · ");
        let used: usize = left.iter().map(Span::width).sum();
        let right = if used + right.chars().count() + 12 > edge {
            String::new()
        } else {
            right
        };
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
        let settled = open.is_empty();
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
        if p.order.is_empty() {
            return;
        }
        let head = if settled && answered > 0 {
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
        let note = if settled && !self.assistant_holding() {
            ""
        } else if wide {
            "enter sends · u takes it back for 5s"
        } else {
            "enter sends · u takes it back"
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

    /// The decisions, and the sections under them.
    fn page_blocks(&self, width: usize, form: u8, now_ms: u64, now: Instant) -> Vec<Block> {
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let edge = width.saturating_sub(1);
        let mut out: Vec<Block> = Vec::new();
        let Some(p) = &self.assistant.page else {
            return out;
        };
        let roomy = form == 0;
        // The titles of the answered ones share a column.
        let titles: HashMap<i64, String> = p
            .order
            .iter()
            .filter_map(|id| {
                let i = p.items.get(id).cloned().or_else(|| self.page_item(*id))?;
                Some((*id, self.assistant_title(&i, now_ms)))
            })
            .collect();
        let title_w = p
            .order
            .iter()
            .filter(|id| !matches!(self.page_stand(**id), Stand::Open | Stand::Returned))
            .filter_map(|id| titles.get(id))
            .map(|t| t.chars().count())
            .max()
            .unwrap_or(0)
            .min(if width >= WIDE { 26 } else { 24 });
        let mut single = true;
        for id in &p.order {
            let sel = Sel::Item(*id);
            let selected = p.cursor.as_ref() == Some(&sel);
            let title = titles.get(id).cloned().unwrap_or_default();
            let line = |rest: Vec<Span<'static>>| {
                let mut spans = vec![
                    Span::styled(if selected { "❯ " } else { "  " }, lavender),
                    Span::styled(pad(&clip(&title, title_w), title_w + 2), grey),
                ];
                spans.extend(rest);
                let mut l = CardLines::default();
                l.push(Line::from(spans));
                l
            };
            let room = edge.saturating_sub(title_w + 4);
            let stand = self.page_stand(*id);
            let is_open = matches!(stand, Stand::Open | Stand::Returned);
            let mut keep = None;
            let block = match stand {
                Stand::Answered(a) => {
                    let (tail, back) = self.answer_tail(a, width < WIDE, now);
                    let key = if width < WIDE {
                        " · u"
                    } else {
                        " · u take it back"
                    };
                    let after =
                        3 + tail.chars().count() + if back { key.chars().count() } else { 0 };
                    let words = clip(
                        &option_label(&one_line(&a.words.text)),
                        room.saturating_sub(after + "you said \"\"".len()).max(4),
                    );
                    let cut = words != option_label(&one_line(&a.words.text));
                    let mut rest = vec![
                        Span::styled("you said \"", grey),
                        Span::raw(words),
                        Span::styled(format!("\" · {tail}"), grey),
                    ];
                    if back {
                        rest.push(Span::styled(" · ", grey));
                        rest.push(Span::styled("u", lavender));
                        rest.push(Span::styled(
                            key.trim_start_matches(" · u").to_owned(),
                            grey,
                        ));
                    }
                    let mut l = line(rest);
                    // Under the cursor, all of what was cut.
                    if selected && cut {
                        let whole = option_label(&one_line(&a.words.text));
                        let all = super::wrap(&whole, edge.saturating_sub(INDENT + LABEL).max(8));
                        let more = all.len() > 3;
                        for (n, t) in all.into_iter().take(3).enumerate() {
                            let label = if n == 0 { "you said" } else { "" };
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
                Stand::Gone => line(vec![Span::styled(
                    clip("resolved without you · the session moved on", room),
                    grey,
                )]),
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
                _ => match self.page_item(*id) {
                    Some(i) if selected => {
                        let (lines, k) = self.page_open_decision(&i, &title, width, now_ms);
                        keep = k;
                        lines
                    }
                    Some(i) => self.page_closed_decision(&i, &title, width, form, now_ms),
                    None => continue,
                },
            };
            let one = !is_open && !(selected && block.len() > 1);
            out.push(Block {
                sel: Some(sel),
                gap: roomy && !out.is_empty() && !(one && single),
                out: block,
                keep,
            });
            single = one;
        }
        let said = |text: String, gap: bool| Block {
            sel: None,
            gap,
            keep: None,
            out: CardLines {
                lines: vec![Line::styled(text, grey)],
                ..CardLines::default()
            },
        };
        if self.page_open_ids().is_empty() {
            let short = p.project.rsplit('/').next().unwrap_or_default();
            let what = if p.order.is_empty() { "in" } else { "else in" };
            out.push(said(
                format!(" Nothing {what} {} needs you.", project_name(short)),
                true,
            ));
        }
        let mut first = true;
        for s in SECTIONS {
            let rows = self.page_section(s);
            if rows.is_empty() {
                continue;
            }
            let open = p.open.contains(&s);
            let sel = Sel::Section(s);
            let selected = p.cursor.as_ref() == Some(&sel);
            let name = match s {
                Section::Working => "Working".to_owned(),
                Section::ToCheck => "To check".to_owned(),
                Section::Handled => format!("Handled since {}", clock(self.assistant.since)),
            };
            let text = format!("{name}  {} {}", rows.len(), if open { "▾" } else { "▸" });
            let mut l = CardLines::default();
            l.push(if selected {
                Line::from(vec![
                    Span::styled("❯ ", lavender),
                    Span::styled(text, lavender),
                ])
            } else {
                Line::styled(format!(" {text}"), grey)
            });
            out.push(Block {
                sel: Some(sel),
                gap: first || (roomy && open),
                keep: None,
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
                        let Some(s) = self.assistant_session(id) else {
                            continue;
                        };
                        let mut l = CardLines::default();
                        l.push(session_line(s, selected, edge));
                        l
                    }
                    Sel::Item(id) => {
                        let Some(i) = self.page_item(*id) else {
                            continue;
                        };
                        let title = self.assistant_title(&i, now_ms);
                        if selected {
                            self.page_open_decision(&i, &title, width, now_ms).0
                        } else {
                            self.page_closed_decision(&i, &title, width, 1, now_ms)
                        }
                    }
                    _ => continue,
                };
                out.push(Block {
                    sel: Some(sel),
                    gap: false,
                    keep: None,
                    out: l,
                });
            }
        }
        out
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
        let when = age(now_ms, Some(i.created_at));
        let sep = if out.is_empty() { "" } else { " · " };
        out.push(Span::styled(format!("{sep}{when}"), grey));
        out
    }

    /// What the owner meets on opening a decision, short: the reply to agree with, or that
    /// there is none and how many answers there are.
    pub(super) fn page_hint(&self, i: &AItem, max: usize, now_ms: u64) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let one = |t: String| vec![Span::styled(clip(&t, max), grey)];
        if self
            .assistant
            .overview
            .as_ref()
            .is_some_and(|ov| ov.judging.contains(&i.session_id))
        {
            return one("reading it…".into());
        }
        let card = self.assistant.page.as_ref().and_then(|p| p.read.get(&i.id));
        let b = self.assistant_brief_of(i, card, now_ms);
        match &b.rec {
            Rec::Say(t) if b.guess => {
                let words = first_sentence(&option_label(t)).0;
                let words = clip(&words, max.saturating_sub("guess \"\"".len()).max(8));
                vec![Span::styled(format!("guess \"{words}\""), grey)]
            }
            Rec::Parts => one(parts::parts_hint(&b)),
            Rec::Say(t) => {
                let words = first_sentence(&option_label(t)).0;
                let words = clip(&words, max.saturating_sub("I'd say \"\"".len()).max(8));
                vec![
                    Span::styled("I'd say \"", grey),
                    Span::raw(words),
                    Span::styled("\"", grey),
                ]
            }
            Rec::Open => one("answer in the session".into()),
            Rec::TakeOff => one("I'd take it off the list".into()),
            Rec::Leave(_) => one("I'd leave it".into()),
            Rec::Keep => one("check what I said".into()),
            Rec::NoLean(_) => {
                let open = self.assistant_open_of(i);
                let peek = card.and_then(|c| c.peek.as_ref());
                let none = if b.look_first.is_some() {
                    "look first"
                } else {
                    "no suggestion"
                };
                match super::picks(i, peek, open.as_ref()).0.len() {
                    0 => one(none.into()),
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
        let back = self.assistant.returned.get(&i.id).map(|r| r.said());
        let row = |right: Vec<Span<'static>>| {
            let room = edge.saturating_sub(w(&right) + 4);
            ends(
                vec![Span::raw("  "), Span::styled(clip(title, room), bold)],
                right,
                edge,
            )
        };
        if form > 0 {
            let when = age(now_ms, Some(i.created_at));
            let right = match back {
                Some(t) => vec![Span::styled(clip(&t, edge / 2), Style::new().fg(AMBER))],
                // Nothing to answer: whose it is.
                None if SENT_KINDS.contains(&i.kind.as_str()) => {
                    self.page_meta(i, width >= WIDE, now_ms)
                }
                None => {
                    let mut r = self.page_hint(i, (edge / 2).saturating_sub(6), now_ms);
                    r.push(Span::styled(format!(" · {when}"), grey));
                    r
                }
            };
            out.push(row(right));
            return out;
        }
        out.push(row(match back {
            Some(t) => vec![Span::styled(clip(&t, edge / 2), Style::new().fg(AMBER))],
            None => self.page_meta(i, true, now_ms),
        }));
        let hint = match self.assistant.returned.get(&i.id) {
            Some(r) => {
                let (lead, tail) = ("your words: \"", "\" · enter sends again");
                let room = (edge * 2 / 3).saturating_sub(lead.len() + tail.chars().count());
                let words = clip(&option_label(&one_line(&r.words.text)), room.max(8));
                vec![Span::styled(format!("{lead}{words}{tail}"), grey)]
            }
            None => self.page_hint(i, 48, now_ms),
        };
        let b = self.assistant_brief_of(i, None, now_ms);
        let room = edge.saturating_sub(INDENT + w(&hint) + 4);
        out.push(ends(
            vec![
                Span::raw(" ".repeat(INDENT)),
                // Under a topic, what it needs; under that, what is going on.
                Span::styled(
                    clip(
                        &one_line(if b.topic.is_some() {
                            &b.needs
                        } else {
                            &b.going_on
                        }),
                        room,
                    ),
                    grey,
                ),
            ],
            hint,
            edge,
        ));
        out
    }

    /// The decision under the cursor: the card's brief and its answers, and the lines of the
    /// question the keys answer, when it asks several.
    fn page_open_decision(
        &self,
        i: &AItem,
        title: &str,
        width: usize,
        now_ms: u64,
    ) -> (CardLines, Option<(usize, usize)>) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let mut out = CardLines::default();
        let w = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
        let right = match self.assistant.returned.get(&i.id) {
            Some(r) => vec![Span::styled(
                clip(&r.said(), edge / 2),
                Style::new().fg(AMBER),
            )],
            None => self.page_meta(i, wide, now_ms),
        };
        let room = edge.saturating_sub(w(&right) + 4);
        let named = clip(title, room);
        let card = self.assistant.card.as_ref().filter(|c| c.id == i.id);
        let b = self.assistant_brief_of(i, card, now_ms);
        let said_once = named == title && title == b.needs;
        out.push(ends(
            vec![Span::styled("❯ ", lavender), Span::styled(named, bold)],
            right,
            edge,
        ));
        let peek = card.and_then(|c| item_peek(i, c.peek.as_ref()));
        let open = self.assistant_open_of(i);
        let none = Open::default();
        let o = open.as_ref().unwrap_or(&none);
        let target = self
            .assistant_session_of(i)
            .and_then(|s| self.link_target(s));
        let linker = Linker {
            target: target.as_ref(),
            prs: &o.prs,
        };
        let at = INDENT + LABEL;
        let text_w = edge.saturating_sub(at).max(8);
        let label =
            |l: &str| Span::styled(format!("{}{}", " ".repeat(INDENT), pad(l, LABEL)), grey);
        let indent = || Span::raw(" ".repeat(at));
        let from = out.len();
        let several = matches!(b.rec, Rec::Parts);
        // Several questions take the room on a narrow page.
        if wide || !several {
            out.wrapped(
                vec![label("Going on")],
                vec![indent()],
                &b.going_on,
                linker,
                text_w,
                Some(if wide { GOING_ON } else { 1 }),
                Style::new(),
            );
        }
        let sent = SENT_KINDS.contains(&i.kind.as_str());
        if sent {
            let reply = i.reply.as_deref().map(one_line).unwrap_or_default();
            let words = if reply.is_empty() {
                "(not kept)".to_owned()
            } else {
                format!("\"{reply}\"")
            };
            for (n, l) in super::wrap(&words, text_w).into_iter().take(3).enumerate() {
                let lead = if n == 0 { label("I said") } else { indent() };
                out.push(Line::from(vec![lead, Span::styled(l, bold)]));
            }
        }
        // Not said again where the title said all of it.
        if !said_once {
            out.wrapped(
                vec![label("Needs you")],
                vec![indent()],
                &b.needs,
                linker,
                text_w,
                Some(3),
                if b.needs_amber {
                    Style::new().fg(AMBER)
                } else {
                    grey
                },
            );
        }
        // Colour is for what needs the owner: a pull request's number is only underlined.
        out.plain_links(from);

        // What the assistant would say or do, and why.
        let (list, source) = match card {
            Some(_) => self.assistant.card_picks(i, open.as_ref(), Some(&b)),
            None => (Vec::new(), Source::ReadyMade),
        };
        let mine = match &b.rec {
            Rec::Say(t) => list.iter().position(|a| answer_key(a) == answer_key(t)),
            _ => None,
        };
        let typed = !self.assistant.draft.is_empty();
        let key = |k: &str, w: &str| {
            vec![
                Span::styled(k.to_owned(), lavender),
                Span::styled(format!(" {w}"), grey),
            ]
        };
        let right = match &b.rec {
            _ if typed || several => Vec::new(),
            Rec::Open => key("tab", "open"),
            Rec::Keep => key("tab", "keep"),
            Rec::NoLean(_) => self
                .page_pr(i, &b)
                .map(|p| key("b", &format!("look at #{}", p.number)))
                .unwrap_or_default(),
            _ => key("tab", "agree"),
        };
        // On the questions that wait for it, however many have an answer already.
        let look = self
            .page_pr(i, &b)
            .filter(|_| several)
            .map(|p| key("b", &format!("look at #{}", p.number)))
            .unwrap_or_default();
        let lines_w = text_w.saturating_sub(if right.is_empty() { 0 } else { w(&right) + 2 });
        let why = brief::why_line(&b, self.assistant_level_of(i), wide);
        let mut keep = None;
        match &b.rec {
            Rec::Parts => {
                let place = parts::Place {
                    indent: INDENT,
                    text: at,
                    edge,
                    wide,
                };
                let why = why.clone().filter(|_| wide).map(|w| own_ground(&w));
                keep = Some(parts::part_lines(&mut out, &b, card, &place, look, why));
            }
            Rec::Say(t) => {
                let t = option_label(t);
                let number = mine.map(|n| format!("{}  ", n + 1)).unwrap_or_default();
                let nw = number.chars().count();
                let room = lines_w.saturating_sub(nw).max(8);
                // A long one by its first sentence, and how much more `tab` puts on the line.
                let whole = super::wrap(&format!("\"{t}\""), room);
                let (first, more) = first_sentence(&t);
                let (lines, rest) = if whole.len() <= 2 || more == 0 {
                    (whole, None)
                } else {
                    let s = if more == 1 { "" } else { "s" };
                    (
                        super::wrap(&format!("\"{first}\""), room),
                        Some(format!("… {more} more sentence{s}")),
                    )
                };
                for (n, l) in lines.into_iter().enumerate() {
                    let mut spans = vec![if n == 0 { label(b.says()) } else { indent() }];
                    spans.push(if n == 0 {
                        Span::styled(number.clone(), lavender)
                    } else {
                        Span::raw(" ".repeat(nw))
                    });
                    let words = if b.guess { Style::new() } else { bold };
                    spans.push(Span::styled(l, words));
                    out.push(Line::from(spans));
                    if n == 0 && !right.is_empty() {
                        out.right_align(right.clone(), edge);
                    }
                }
                if let Some(r) = rest {
                    out.push(Line::from(vec![
                        indent(),
                        Span::raw(" ".repeat(nw)),
                        Span::styled(r, grey),
                    ]));
                }
            }
            other => {
                let quiet = matches!(other, Rec::NoLean(_));
                let head = b
                    .looks()
                    .unwrap_or(if quiet { "I'd say" } else { "I'd do" });
                let words = other.words().unwrap_or_default();
                for (n, l) in wrap_even(&words, lines_w).into_iter().enumerate() {
                    let lead = if n == 0 { label(head) } else { indent() };
                    let style = if quiet { grey } else { Style::new() };
                    out.push(Line::from(vec![lead, Span::styled(l, style)]));
                    if n == 0 && !right.is_empty() {
                        out.right_align(right.clone(), edge);
                    }
                }
            }
        }
        if let Some(why) = why.filter(|_| !several) {
            for l in super::wrap(&own_ground(&why), text_w) {
                out.push(Line::from(vec![indent(), Span::styled(l, grey)]));
            }
        }

        // The answers, one to a line. Several questions of the session's own have none to
        // number: its card lists them.
        let questions = asked(peek);
        if several {
            return (out, keep);
        }
        if list.is_empty() && questions.len() > 1 && !sent {
            out.push(Line::from(vec![
                indent(),
                Span::styled(format!("It asks {} questions: ", questions.len()), grey),
                Span::styled("→", lavender),
                Span::styled(" shows them", grey),
            ]));
        }
        let draft = self.assistant.draft.text.trim().to_owned();
        let picked = list
            .iter()
            .position(|a| !draft.is_empty() && answer_key(a) == answer_key(&draft));
        for (n, a) in list.iter().enumerate() {
            let (num, words) = match picked {
                None => (lavender, Style::new()),
                Some(p) if p == n => (lavender.add_modifier(Modifier::BOLD), bold),
                Some(_) => (grey, grey),
            };
            let tag = match mine == Some(n) {
                true if b.guess => "  ← my guess",
                true => "  ← I'd say",
                false => "",
            };
            // All of it: it is what a number sends.
            let room = edge.saturating_sub(9 + tag.chars().count()).max(8);
            let mut lines = super::wrap(&option_label(a), room).into_iter();
            let text = lines.next().unwrap_or_default();
            let used = text.chars().count();
            let mut spans = vec![
                Span::raw(" ".repeat(6)),
                Span::styled(format!("{}  ", n + 1), num),
                Span::styled(text, words),
                Span::styled(tag, grey),
            ];
            let rest: Vec<String> = lines.collect();
            // What the session said of its own option, where there is room.
            let about = questions
                .first()
                .filter(|_| source == Source::Options)
                .and_then(|q| q.options.get(n))
                .and_then(|o| o.description.as_deref())
                .map(one_line)
                .unwrap_or_default();
            let left = room.saturating_sub(used + 3);
            if !about.is_empty() && left >= 24 && rest.is_empty() {
                spans.push(Span::styled(format!("   {}", clip(&about, left)), grey));
            }
            out.push(Line::from(spans));
            for l in rest {
                out.push(Line::from(vec![
                    Span::raw(" ".repeat(9)),
                    Span::styled(l, words),
                ]));
            }
        }
        (out, None)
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
        let target = self
            .assistant_session_of(&i)
            .and_then(|s| self.link_target(s));
        let linker = Linker {
            target: target.as_ref(),
            prs: &open.prs,
        };
        let mut recent = CardLines::default();
        self.card_recent(&mut recent, card, &i, width, linker, true);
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

/// A question without the options the server lists after it, `Which plan? (The first · Both)`:
/// a title has room for the question only.
fn without_options(text: &str) -> &str {
    let t = text.trim_end();
    if !t.ends_with(')') {
        return text;
    }
    let mut deep = 0;
    for (at, c) in t.char_indices().rev() {
        match c {
            ')' => deep += 1,
            '(' => deep -= 1,
            _ => {}
        }
        if deep == 0 {
            let asked = t[..at].trim_end();
            return if t[at..].contains(" · ") && !asked.is_empty() {
                asked
            } else {
                text
            };
        }
    }
    text
}

/// A why-line that opens on its own ground (`your rule: …`) without the `Why: ` before it.
fn own_ground(why: &str) -> String {
    let Some(rest) = why.strip_prefix("Why: ") else {
        return why.to_owned();
    };
    let low = rest.to_lowercase();
    if ["your rule", "you said", "a rule of thumb"]
        .iter()
        .any(|g| low.starts_with(g))
    {
        super::capitalized(rest)
    } else {
        why.to_owned()
    }
}

/// `text` wrapped at `width`, narrower when that would leave a single word on the last line.
fn wrap_even(text: &str, width: usize) -> Vec<String> {
    let alone = |l: &[String]| l.len() > 1 && l.last().is_some_and(|l| !l.trim().contains(' '));
    let whole = super::wrap(text, width);
    if !alone(&whole) {
        return whole;
    }
    (width / 2..width)
        .rev()
        .map(|w| super::wrap(text, w.max(8)))
        .find(|l| !alone(l) && l.len() == whole.len())
        .unwrap_or(whole)
}

/// `keys` joined in `room` characters: those that go soonest left out first.
fn fit_keys(mut keys: Vec<(String, u8)>, room: usize) -> String {
    loop {
        let text = keys
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        if text.chars().count() <= room {
            return text;
        }
        let soonest = keys.iter().map(|(_, d)| *d).max().unwrap_or(0);
        if soonest == 0 {
            return truncate(&text, room);
        }
        keys.retain(|(_, d)| *d != soonest);
    }
}

/// A working session's row.
fn session_line(s: &FleetSession, selected: bool, edge: usize) -> Line<'static> {
    let grey = Style::new().fg(GREY);
    let lavender = Style::new().fg(LAVENDER);
    let name = clip(&one_line(&s.info.name), 32);
    let text = clip(&one_line(&summary(s)), edge.saturating_sub(4 + 32 + 2));
    Line::from(vec![
        Span::styled(if selected { "❯   " } else { "    " }, lavender),
        Span::styled(
            pad(&name, 34),
            if selected { lavender } else { Style::new() },
        ),
        Span::styled(text, grey),
    ])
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
