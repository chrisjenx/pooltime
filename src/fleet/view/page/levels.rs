//! What the owner does about how much the assistant decides: answer a change or take it back, set a
//! level, a rule or a limit, undo a decision. Nothing here happens without a press, and what goes to
//! the server is what stood on the screen.

use std::collections::BTreeSet;
use std::time::Instant;

use serde_json::{json, Value};

use super::super::app::{within, Action, App};
use super::super::input::Input;
use super::data::Read;
use super::rows::Row;
use super::script;
use super::{Behind, Do, Held, HeldState, Key, Open, Page, Send, Spot, GIVE_UP, TOO_SOON};
use crate::fleet::list::levels::{Area, Change, Decision, Level, Said, Sum, What};

/// What a change can be answered with, before the owner's own words.
pub(super) const SAYS: [&str; 3] = [
    "Yes, from now on",
    "No, keep asking me",
    "No, and don't suggest it again",
];

/// Whether the page can show all that a yes to `c` is to. What it can't it leaves out.
pub(super) fn here(c: &Change) -> bool {
    match &c.what {
        What::Level { .. } | What::Rule { .. } => true,
        // One from before a change named its step: a yes wouldn't do what the frame says.
        What::Check { name, step, .. } => {
            let known = c.reading.as_ref().is_none_or(|r| r.more.is_empty());
            known && step.as_ref() == Some(name)
        }
        What::Stages { before, stages } => before.iter().chain(stages).all(|s| s.more.is_empty()),
    }
}

/// What a change has come to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Went {
    /// They said yes, and it is so.
    Holds,
    /// They said yes, and it is so no longer.
    Back,
    No,
}

pub(super) fn went(read: &Read, n: u64, c: &Change) -> Went {
    if c.verdict.as_ref().is_none_or(|v| v.said != Said::Yes) {
        return Went::No;
    }
    if read.whole.holds(n) {
        Went::Holds
    } else {
        Went::Back
    }
}

/// The rule that change `n` made, while it holds.
fn rule_of(read: &Read, n: u64) -> Option<u64> {
    let mut all = read.whole.rules_of(None);
    all.find(|(_, r)| r.change == Some(n)).map(|(l, _)| l)
}

/// The areas of a decision in which the assistant could be made to ask again.
pub(super) fn again(read: &Read, d: &Decision) -> Vec<Area> {
    let all = d.areas.keys().copied();
    all.filter(|a| read.whole.level(*a) > Level::Ask).collect()
}

impl Held {
    /// A yes to a change.
    pub(super) fn is_yes(&self) -> bool {
        matches!(self.key, Key::Change(_)) && self.picked == Some(1)
    }

    /// The seconds until it goes.
    pub(super) fn left(&self, now: Instant) -> u128 {
        let left = self.due.saturating_duration_since(now);
        left.as_millis().div_ceil(1000)
    }
}

impl Send {
    /// What the owner said to a change.
    pub fn said(&self) -> anyhow::Result<Said> {
        Ok(match (self.picked, &self.words) {
            (Some(1), None) => Said::Yes,
            (Some(2), None) => Said::No,
            (Some(3), None) => Said::Never,
            (None, Some(_)) => Said::Words,
            _ => anyhow::bail!("that is no answer to a change"),
        })
    }
}

/// Note which rows of the open change were in view, `shown` being the window's.
pub(super) fn was_read(page: &Page, rows: &[Row], shown: (usize, usize)) {
    let Some(key @ Key::Change(_)) = page.open_question() else {
        return;
    };
    let Key::Change(n) = key else { return };
    let asks = page.read.as_ref().and_then(|r| r.whole.changes.get(n));
    let Some(asks) = asks.map(Change::asks) else {
        return;
    };
    // What says something else now has to be read again.
    let drawn = Some((*n, asks));
    if *page.view.drawn.borrow() != drawn || page.scripts.is_framed_anew() {
        page.view.drawn.replace(drawn);
        page.view.read.replace(Default::default());
    }
    let its = |r: &Row| match &r.spot {
        Some(Spot::Question(k) | Spot::Read(k, _)) => k == key,
        _ => false,
    };
    let all: Vec<usize> = (0..rows.len()).filter(|i| its(&rows[*i])).collect();
    // Other rows in another window.
    let size = (page.view.size.get().0, all.len());
    let mut read = page.view.read.borrow_mut();
    if read.0 != size {
        *read = (size, BTreeSet::new());
    }
    let seen = all.iter().enumerate();
    let seen = seen.filter(|(_, row)| (shown.0..shown.1).contains(*row));
    read.1.extend(seen.map(|(i, _)| i));
    let whole = !page.view.cut.get();
    // None of it is drawn while something else has the page, such as what was searched for.
    let whole = whole && !all.is_empty() && read.1.len() == all.len();
    page.view.read_all.set(whole);
    if whole {
        page.scripts.frame_was_read();
    }
}

impl super::Words {
    /// The list has what was written as a rule or a limit: it need not stand there any longer.
    pub(super) fn set_as_written(&mut self, read: &Read) {
        let same = |a: &str, b: &str| a.split_whitespace().eq(b.split_whitespace());
        let l = &read.whole;
        self.rules.retain(|area, i| {
            let mut its = l.rules_of(Some(*area));
            i.is_empty() || !its.any(|(_, r)| same(&r.text, &i.text))
        });
        let limit = crate::fleet::list::levels::Sum::read(&self.limit.text).ok();
        if limit.is_some() && limit.as_ref() == l.limit() {
            self.limit = Input::default();
        }
    }
}

impl Page {
    /// The level that choice `n` of the open levels is, from 1.
    pub(super) fn nth_level(&self, n: usize) -> Option<Spot> {
        let a = self.behind.as_ref()?.area?;
        // There a number is the limit.
        if a == Area::Money {
            return None;
        }
        let its = self.read.as_ref()?.offered.get(&a)?;
        Some(Spot::Level(a, its.get(n.checked_sub(1)?)?.level))
    }

    /// Whether decision `n` is only announced.
    pub(super) fn announced(&self, n: u64) -> bool {
        let read = self.read.as_ref();
        let d = read.and_then(|r| r.whole.decisions.get(&n));
        d.is_some_and(|d| d.not_before.is_some() && d.gone_at.is_none())
    }

    pub(super) fn set(
        &mut self,
        what: String,
        body: Value,
        not: &'static str,
        now: Instant,
    ) -> Action {
        self.words.failed = None;
        self.note("on its way…", now);
        Action::Page(Do::Set {
            list: self.list.clone(),
            what,
            body,
            not,
        })
    }

    /// The field was sent or cleared: the next `enter` was meant for that, so it is not to do what the
    /// cursor stood on behind it.
    pub(super) fn off_a_press(&mut self) {
        self.at = match &self.at {
            // Their own words are typed there, not in the field.
            Spot::Choice(k, n) if self.options(k).is_some_and(|all| *n <= all) => {
                Spot::Question(k.clone())
            }
            Spot::DropYes(n) if self.dropping == Some(*n) => Spot::DropNo(*n),
            Spot::DropYes(n) => Spot::Request(*n),
            Spot::Back(n) => Spot::Question(Key::Change(*n)),
            Spot::Level(a, _) => Spot::Area(*a),
            Spot::UndoYes(n) if self.undoing == Some(*n) => Spot::UndoNo(*n),
            Spot::UndoYes(n) | Spot::Again(n, _) => Spot::Decision(*n),
            Spot::EndRule(n) => Spot::Rule(*n),
            Spot::EndWay(step) => Spot::Way(step.clone()),
            _ => return,
        };
    }

    fn too_soon(&mut self, now: Instant) -> bool {
        let soon = within(self.came_up, now, TOO_SOON);
        if soon {
            self.note("not sent: enter again", now);
        }
        soon
    }

    /// Show the assistant's own page, with the cursor on the first of what it may decide.
    pub(super) fn open_itself(&mut self) {
        if self.behind.is_some() {
            return;
        }
        if self.read.is_none() {
            // What opens with the list would be hidden behind it.
            self.to_itself = true;
            return;
        }
        if self.find.is_some() {
            self.found_nothing();
        }
        let areas = self.read.as_ref().is_some_and(|r| !r.offered.is_empty());
        let first = if areas {
            Spot::Area(Area::Merge)
        } else {
            Spot::Steps
        };
        self.behind = Some(Behind {
            area: None,
            step: None,
            open: self.open.take(),
            at: std::mem::replace(&mut self.at, first),
            top: self.view.top.replace(0),
            trail: self.view.trail.take(),
        });
        (self.undoing, self.dropping) = (None, None);
        self.view.anchor.replace(None);
        self.view.loose.set(false);
    }

    /// Whether the list waits, as it was, behind the assistant's own page, with what was open there.
    pub(super) fn behind_mut(&mut self) -> Option<(&mut Option<Open>, &mut Spot)> {
        self.behind.as_mut().map(|b| (&mut b.open, &mut b.at))
    }

    /// Back to the list, as it was before.
    pub(super) fn leave_behind(&mut self) {
        let Some(b) = self.behind.take() else {
            return;
        };
        self.open = b.open;
        self.undoing = None;
        self.at = match self.still(b.at) {
            // Nothing is answered by an `enter` that was meant for the other page, and what it asked before
            // it does something isn't asked any more.
            Spot::Choice(k, _) => Spot::Question(k),
            Spot::DropYes(n) | Spot::DropNo(n) => Spot::Drop(n),
            Spot::UndoYes(n) | Spot::UndoNo(n) | Spot::Again(n, _) => Spot::Decision(n),
            Spot::Back(n) => Spot::Question(Key::Change(n)),
            at => at,
        };
        self.view.top.set(b.top);
        self.view.trail.replace(b.trail);
        self.view.anchor.replace(None);
    }

    /// `at`, or the row of what it was in, where that isn't open any more.
    pub(super) fn still(&self, at: Spot) -> Spot {
        match super::draw::open_of(&at) {
            Some(o) if self.open.as_ref() != Some(&o) => match o {
                Open::Question(k) => Spot::Question(k),
                Open::Request(n) => Spot::Request(n),
                Open::Decision(n) => Spot::Decision(n),
                Open::Levels(a) => Spot::Area(a),
                Open::Rule(_) => Spot::Nowhere,
            },
            _ => at,
        }
    }

    /// Open area `a`, with the cursor on the level that it is at.
    fn show_area(&mut self, a: Area, now: Instant) {
        let Some((read, b)) = self.read.as_ref().zip(self.behind.as_mut()) else {
            return;
        };
        let is = read.whole.level(a);
        (b.area, b.step, self.level_was) = (Some(a), None, is);
        self.open = Some(Open::Levels(a));
        (self.undoing, self.came_up) = (None, Some(now));
        self.at = match read.does(a, is) {
            Some(_) => Spot::Level(a, is),
            None => Spot::Area(a),
        };
    }

    /// Close the open area; with `say` the bottom line tells that it stays as it is.
    pub(super) fn fold_area(&mut self, say: bool, now: Instant) {
        let Some(a) = self.behind.as_mut().and_then(|b| b.area.take()) else {
            return;
        };
        (self.open, self.undoing) = (None, None);
        self.at = Spot::Area(a);
        if say && !self.sets(a) {
            self.note(format!("Nothing changed: {}.", self.stays(a)), now);
        }
    }

    /// Whether a change of `a` is on its way.
    pub(super) fn sets(&self, a: Area) -> bool {
        self.setting.contains_key(&a)
    }

    /// `Releases stays at “ask about some”`
    pub(super) fn stays(&self, a: Area) -> String {
        let is = self.read.as_ref().map_or(Level::Ask, |r| r.whole.level(a));
        format!("{} stays at “{}”", a.name(), is.name())
    }

    /// Something in an area, or on its page, is closed: the area stays open.
    pub(super) fn in_area(&mut self) {
        let area = self.behind.as_ref().and_then(|b| b.area);
        self.open = area.map(Open::Levels);
    }

    /// What is so from now on with `a` at `level`, where this version has the words for what the server
    /// offers.
    pub(super) fn what_now(&self, a: Area, level: Level) -> Option<&'static str> {
        let does = &self.read.as_ref()?.does(a, level)?.does;
        a.from_now(level).filter(|_| a.does(level) == Some(does))
    }

    /// What they set is so: the bottom line says what that means.
    pub(super) fn is_set(&mut self, now: Instant) {
        let all: Vec<(Area, Level)> = self.setting.iter().map(|(a, s)| (*a, s.level)).collect();
        for (a, l) in all {
            self.is_at(a, l, now);
        }
    }

    fn is_at(&mut self, a: Area, l: Level, now: Instant) {
        let Some((s, read)) = self.setting.get(&a).zip(self.read.as_ref()) else {
            return;
        };
        // Another limit is no other level.
        let same = a == Area::Money && read.whole.moved(a).map(|m| m.at) == s.moved_at;
        if read.whole.level(a) != l || same {
            return;
        }
        let limit = read.whole.limit().filter(|_| a == Area::Money);
        let says = match (limit, self.what_now(a, l)) {
            (Some(most), _) => {
                format!("Set: from now on it spends up to {most} in 30 days without asking you.")
            }
            (_, Some(t)) => format!("Set: from now on {t}."),
            (_, None) => format!("Set: {} is at “{}” now.", a.name(), l.name()),
        };
        self.setting.remove(&a);
        self.note(says, now);
    }
}

/// A level that was set here and isn't on the list yet.
pub(super) struct Setting {
    level: Level,
    /// When the area was last changed before that.
    moved_at: Option<u64>,
    at: Instant,
}

impl Setting {
    /// Whether it may still come.
    pub(super) fn flies(&self, now: Instant) -> bool {
        within(Some(self.at), now, GIVE_UP)
    }
}

impl App {
    pub(super) fn change(&self, n: u64) -> Option<&Change> {
        self.page_read()?.whole.changes.get(&n)
    }

    /// Changes that are new get a row, below the others.
    pub(super) fn changes_sync(&mut self) {
        self.scripts_sync();
        let Some(p) = &self.lists.page else { return };
        let Some(read) = &p.read else { return };
        // One that comes in the place of another gets its row once that lets go of it.
        let next = p.changes.iter().filter_map(|n| script::successor(read, *n));
        let next: Vec<u64> = next.collect();
        let p = self.lists.page.as_mut().expect("it is open");
        let Some(read) = &p.read else { return };
        for (n, c) in &read.whole.changes {
            if c.open() && here(c) && !p.changes.contains(n) && !next.contains(n) {
                p.changes.push(*n);
            }
        }
        // What the choices would do isn't what it was when they were opened.
        if let Some(a) = p.behind.as_ref().and_then(|b| b.area) {
            let is = read.whole.level(a);
            if is != std::mem::replace(&mut p.level_was, is) {
                p.came_up = Some(Instant::now());
                if matches!(p.at, Spot::Level(..)) {
                    p.fold_area(false, Instant::now());
                }
            }
        }
    }

    /// Hold the answer to change `n`. No other question opens after it.
    pub(super) fn answer_change(
        &mut self,
        n: u64,
        picked: Option<usize>,
        words: Option<String>,
        now: Instant,
    ) {
        let key = Key::Change(n);
        let p = self.lists.page.as_mut().expect("it is open");
        if p.open_question() != Some(&key) || p.too_soon(now) {
            return;
        }
        let yes = picked == Some(1);
        if yes && p.view.cut.get() {
            return p.note("not sent: it takes a wider window to read all of it", now);
        }
        if let Some(why) = p.scripts.no_yes.get().filter(|_| yes) {
            return p.note(why.note(), now);
        }
        if yes && !p.view.read_all.get() {
            return p.note(
                "not sent: go through all of it first (↑ ↓, or a larger window)",
                now,
            );
        }
        // Their words were about what they read.
        let next = p.read.as_ref().and_then(|r| script::successor(r, n));
        if words.is_some() && next.is_some() {
            return p.note("not sent: it changed, see what is new", now);
        }
        // To what they had before them, and nothing that came since.
        let drawn = p.view.drawn.borrow().clone();
        let n = if yes { n } else { self.answers_to(n) };
        let key = Key::Change(n);
        let Some(shown) = self.change(n).filter(|c| here(c)).map(Change::asks) else {
            return;
        };
        if yes && drawn != Some((n, shown.clone())) {
            let p = self.page();
            return p.note("not sent: it changed just now, look again", now);
        }
        self.hold(key.clone(), shown, picked, words, yes, now);
        self.close_answered(&key, false, now);
    }

    /// Their yes to change `n` is none: it hasn't gone, or what was before is so again.
    fn take_back(&mut self, n: u64, now: Instant) -> Action {
        let key = Key::Change(n);
        if self.held(&key).is_some() {
            let can = self.can_change(&key);
            let list = self.page().list.clone();
            let held = &mut self.lists.held;
            held.retain(|h| !(can && h.key == key && h.list == list));
            if can {
                self.page().at = Spot::Question(key);
            }
            return Action::None;
        }
        let Some((read, c)) = self.page_read().zip(self.change(n)) else {
            return Action::None;
        };
        if went(read, n, c) != Went::Holds {
            return Action::None;
        }
        let (what, body) = match c.what {
            What::Level { area, from, .. } => {
                ("levels".into(), json!({ "area": area, "level": from }))
            }
            What::Check { ref name, .. } => ("checks/end".into(), json!({ "name": name })),
            What::Stages { .. } => (format!("changes/C{n}/back"), Value::Null),
            What::Rule { .. } => match rule_of(read, n) {
                Some(l) => (format!("rules/L{l}/end"), Value::Null),
                None => return Action::None,
            },
        };
        let p = self.page();
        p.at = Spot::Question(key);
        p.set(what, body, "Not taken back", now)
    }

    /// Put `area` at `level`, as the page shows what that does.
    fn set_level(&mut self, area: Area, level: Level, now: Instant) -> Action {
        let Some(read) = self.page_read() else {
            return Action::None;
        };
        let from = self.lists.page.as_ref().map_or(Level::Ask, |p| p.level_was);
        let moved_at = read.whole.moved(area).map(|m| m.at);
        let does = read.does(area, level).map(|o| o.does.clone());
        let p = self.page();
        let money = (area, level) == (Area::Money, Level::All);
        if let Some(s) = p.setting.get(&area).filter(|s| s.flies(now)) {
            let text = format!("not changed: “{}” is still on its way", s.level.name());
            p.note(text, now);
            return Action::None;
        }
        if level == from && !money {
            p.fold_area(true, now);
            return Action::None;
        }
        if p.too_soon(now) {
            return Action::None;
        }
        let limit = p.words.limit.text.trim().to_owned();
        if money && limit.is_empty() {
            p.note("type the limit first, such as 50 €", now);
            return Action::None;
        }
        // The server says nothing of a limit that is so already.
        let same = (p.read.as_ref().and_then(|r| r.whole.limit()))
            .filter(|most| money && Sum::read(&limit).is_ok_and(|sum| sum == **most));
        if let Some(text) =
            same.map(|most| format!("Nothing changed: the limit is {most} already."))
        {
            p.words.limit.clear();
            p.fold_area(false, now);
            p.note(text, now);
            return Action::None;
        }
        let mut body = json!({ "area": area, "level": level, "from": from, "does": does });
        if money {
            body["limit"] = limit.into();
        } else {
            p.fold_area(false, now);
        }
        let set = Setting {
            level,
            moved_at,
            at: now,
        };
        p.setting.insert(area, set);
        p.set("levels".into(), body, "Not changed", now)
    }

    /// `enter` with a rule or a limit that is typed; `None`: neither is.
    pub(super) fn enter_written(&mut self, now: Instant) -> Option<Action> {
        let p = self.page();
        match p.at.clone() {
            Spot::Level(Area::Money, Level::All) => {
                Some(self.set_level(Area::Money, Level::All, now))
            }
            // It stands there until the list has it.
            Spot::HowTo(a) => {
                let text = p.words.rules.get(&a)?.text.trim().to_owned();
                let body = json!({ "area": a, "text": text });
                let some = !text.is_empty();
                Some(match some {
                    true => p.set("rules".into(), body, "The rule was not taken", now),
                    false => Action::None,
                })
            }
            _ => None,
        }
    }

    /// `enter` on something of what the assistant decides.
    pub(super) fn do_levels(&mut self, at: Spot, now: Instant) -> Action {
        let p = self.page();
        match at {
            Spot::Back(n) => return self.take_back(n, now),
            Spot::Assistant => p.open_itself(),
            Spot::Area(a) => match p.behind.as_ref().is_some_and(|b| b.area == Some(a)) {
                true => p.fold_area(false, now),
                false => p.show_area(a, now),
            },
            Spot::Level(a, l) => return self.set_level(a, l, now),
            Spot::Rule(n) => p.turn(Open::Rule(n), now),
            Spot::EndRule(n) => {
                p.in_area();
                p.at = Spot::Fold(super::Fold::Rules);
                let not = "The rule was not removed";
                return p.set(format!("rules/L{n}/end"), Value::Null, not, now);
            }
            Spot::Decision(n) => p.turn(Open::Decision(n), now),
            Spot::Undo(n) => {
                p.undoing = Some(n);
                p.came_up = Some(now);
                p.at = Spot::UndoNo(n);
            }
            Spot::UndoNo(n) => {
                p.undoing = None;
                p.at = Spot::Undo(n);
            }
            Spot::UndoYes(n) => {
                if p.too_soon(now) {
                    return Action::None;
                }
                p.undoing = None;
                p.in_area();
                p.at = Spot::Decision(n);
                return p.set(
                    format!("decisions/D{n}/undo"),
                    Value::Null,
                    "Not undone",
                    now,
                );
            }
            Spot::Again(n, a) => {
                p.in_area();
                p.at = Spot::Decision(n);
                let body = json!({ "area": a, "level": Level::Ask });
                return p.set("levels".into(), body, "Not changed", now);
            }
            _ => {}
        }
        p.view.loose.set(false);
        Action::None
    }

    /// Whether their yes to `key` is held, or holds: `enter` on it does nothing.
    pub(super) fn said_yes(&self, key: &Key) -> bool {
        let Key::Change(n) = key else { return false };
        match self.held(key) {
            Some(h) => h.is_yes() && h.state != HeldState::Sending,
            None => (self.page_read().zip(self.change(*n)))
                .is_some_and(|(r, c)| went(r, *n, c) == Went::Holds),
        }
    }
}

impl Page {
    fn turn(&mut self, open: Open, now: Instant) {
        self.undoing = None;
        self.came_up = Some(now);
        match self.open.as_ref() == Some(&open) {
            true => self.in_area(),
            false => self.open = Some(open),
        }
    }
}
