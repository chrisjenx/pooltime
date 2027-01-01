//! A script that the owner is asked about: what of it they had before them, all of it over the whole window
//! ([`Reader`]), and what became of it meanwhile. A yes is only ever to what stood on the screen: it is
//! offered once all of the script was in view, and one that changed since is looked at again.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEventKind};
use ratatui::text::Line;
use serde_json::{json, Value};

use super::super::app::{Action, App};
use super::data::{self, Read};
use super::{Behind, Key, Open, Page, Spot};
use crate::fleet::list::levels::{Change, What};

/// The most that is compared line by line, in pairs of lines.
const MOST: usize = 1_000_000;

/// The columns below which a script isn't read.
const LEAST: u16 = 20;

/// The script of `c`.
pub(super) fn text_of(c: &Change) -> Option<&str> {
    match &c.what {
        What::Check { script, .. } => Some(script),
        _ => None,
    }
}

/// Whether `script` can be shown whole, each character of it. The server takes no other.
pub(super) fn shows(script: &str) -> bool {
    let plain = |c: char| matches!(c, '\n' | '\t') || (' '..='~').contains(&c);
    script.chars().all(plain) && crate::fleet::claude::peek::redact(script) == script
}

/// Why there is no yes to a script yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoYes {
    Unseen,
    BeingRead,
    Hidden,
    /// Another took its place, at that time.
    Changed(u64),
}

impl NoYes {
    /// Beside the grey yes.
    pub fn says(self) -> String {
        match self {
            NoYes::Unseen => "read it first".into(),
            NoYes::BeingRead => "once it was checked".into(),
            NoYes::Hidden => "not while part of it is hidden".into(),
            NoYes::Changed(at) => format!("changed at {}", data::clock(at, None)),
        }
    }

    /// At the bottom, when they try.
    pub fn note(self) -> &'static str {
        match self {
            NoYes::Unseen => "not sent: read all of the script first",
            NoYes::BeingRead => "not sent: the automatic check still reads it",
            NoYes::Hidden => "not sent: part of it is hidden",
            NoYes::Changed(_) => "not sent: it changed, see what is new",
        }
    }
}

/// What the owner had before them on this page, before it became something else.
#[derive(Clone, Debug)]
pub(super) struct Had {
    /// The script, if all of it was in view.
    pub script: Option<String>,
    pub at: u64,
    /// They had said yes to that.
    pub yes: bool,
    /// Only what the check found is other now.
    pub same: bool,
}

/// What the page knows of the scripts on it.
#[derive(Default)]
pub(super) struct Scripts {
    /// Those that were wholly in view.
    seen: RefCell<HashSet<String>>,
    /// The one that stands whole in the open frame.
    pub whole: RefCell<Option<String>>,
    /// What [`Self::whole`] was when it was last noted what of the frame was in view.
    framed: RefCell<Option<String>>,
    pub no_yes: Cell<Option<NoYes>>,
    /// The changes that were open here.
    opened: HashSet<u64>,
    /// What stood in the place of a change before.
    pub had: HashMap<u64, Had>,
    /// The yeses that were not taken, with what they were to.
    refused: HashMap<u64, Value>,
    pub reader: Option<Reader>,
}

impl Scripts {
    pub fn was_seen(&self, script: &str) -> bool {
        self.seen.borrow().contains(script)
    }

    /// Whether the frame has another script in it than before, or none: its rows are others then.
    pub fn is_framed_anew(&self) -> bool {
        let whole = self.whole.borrow().clone();
        let anew = *self.framed.borrow() != whole;
        self.framed.replace(whole);
        anew
    }

    /// All of the open frame was in view, and with it the script that stood there whole.
    pub fn frame_was_read(&self) {
        if let Some(s) = self.whole.borrow().as_ref() {
            self.seen.borrow_mut().insert(s.clone());
        }
    }

    pub fn was_opened(&mut self, n: u64) {
        self.opened.insert(n);
    }
}

/// All of a script, over the whole window.
#[derive(Debug)]
pub(super) struct Reader {
    /// What it is for.
    pub step: String,
    pub script: String,
    /// It waits for a yes in the frame that it was opened from.
    pub asked: bool,
    pub top: Cell<usize>,
    /// The rows of it that were in view, at which width, and whether its end is.
    pub read: RefCell<(u16, BTreeSet<usize>)>,
    pub ends: Cell<bool>,
}

impl Reader {
    fn new(step: &str, script: &str, asked: bool) -> Reader {
        Reader {
            step: step.to_owned(),
            script: script.to_owned(),
            asked,
            top: Cell::default(),
            read: RefCell::default(),
            ends: Cell::default(),
        }
    }

    pub fn lines(&self) -> usize {
        self.script.lines().count()
    }
}

/// Note which of the reader's rows were in view; `all` of them are the script's.
pub(super) fn was_in_view(page: &Page, shown: (usize, usize), all: usize) {
    let Some(r) = &page.scripts.reader else {
        return;
    };
    let mut read = r.read.borrow_mut();
    let width = page.view.size.get().0;
    // Too narrow for a line of it.
    if width < LEAST || all == 0 {
        return;
    }
    if read.0 != width {
        *read = (width, BTreeSet::new());
    }
    read.1.extend(shown.0..shown.1.min(all));
    if read.1.len() == all {
        let mut seen = page.scripts.seen.borrow_mut();
        seen.insert(r.script.clone());
    }
}

/// A line of a script beside another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Beside {
    /// By its number in the old one, from 1.
    Gone(usize, String),
    New(usize, String),
    Same(usize, String),
}

/// How `new` differs from `old`, line by line. `None`: too long to tell.
pub(super) fn beside(old: &str, new: &str) -> Option<Vec<Beside>> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let first = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let rest = a[first..].iter().rev().zip(b[first..].iter().rev());
    let last = rest.take_while(|(x, y)| x == y).count();
    let (x, y) = (&a[first..a.len() - last], &b[first..b.len() - last]);
    if x.len().saturating_mul(y.len()) > MOST {
        return None;
    }
    // The longest run of lines in common, from each pair of places on.
    let wide = y.len() + 1;
    let mut common = vec![0u32; (x.len() + 1) * wide];
    for i in (0..x.len()).rev() {
        for j in (0..y.len()).rev() {
            common[i * wide + j] = match x[i] == y[j] {
                true => common[(i + 1) * wide + j + 1] + 1,
                false => common[(i + 1) * wide + j].max(common[i * wide + j + 1]),
            };
        }
    }
    let same = |n: usize| Beside::Same(n + 1, b[n].to_owned());
    let mut out: Vec<Beside> = (0..first).map(same).collect();
    let (mut i, mut j) = (0, 0);
    while i < x.len() || j < y.len() {
        if i < x.len() && j < y.len() && x[i] == y[j] {
            out.push(same(first + j));
            (i, j) = (i + 1, j + 1);
        } else if j == y.len()
            || i < x.len() && common[(i + 1) * wide + j] >= common[i * wide + j + 1]
        {
            out.push(Beside::Gone(first + i + 1, x[i].to_owned()));
            i += 1;
        } else {
            out.push(Beside::New(first + j + 1, y[j].to_owned()));
            j += 1;
        }
    }
    out.extend((b.len() - last..b.len()).map(same));
    Some(out)
}

/// The open change that took the place of change `n`, which nobody answered.
pub(super) fn successor(read: &Read, n: u64) -> Option<u64> {
    let all = &read.whole.changes;
    let mut last = n;
    // A later one always has a higher number.
    while let Some((m, _)) = all.range(last + 1..).find(|(_, c)| c.follows == Some(last)) {
        last = *m;
    }
    let c = all.get(&last).filter(|_| last != n)?;
    (c.open() && super::levels::here(c)).then_some(last)
}

impl Page {
    /// Change `new` stands from now on where `n` stood.
    fn in_its_place(&mut self, n: u64, new: u64) {
        let Some((c, next)) = self.read.as_ref().and_then(|r| {
            let all = &r.whole.changes;
            Some((all.get(&n)?, all.get(&new)?))
        }) else {
            return;
        };
        let yes = self.scripts.refused.remove(&n).is_some();
        let script = text_of(c).filter(|s| self.scripts.was_seen(s));
        let had = Had {
            script: script.map(str::to_owned),
            at: next.at,
            yes,
            same: false,
        };
        if self.scripts.opened.contains(&n) {
            self.scripts.had.insert(new, had);
        }
        self.changes.retain(|x| *x != new);
        for x in self.changes.iter_mut().filter(|x| **x == n) {
            *x = new;
        }
        let own = self.words.own.remove(&Key::Change(n));
        if let Some(own) = own {
            self.words.own.entry(Key::Change(new)).or_insert(own);
        }
        let of = |s: &Spot| super::draw::open_of(s) == Some(Open::Question(Key::Change(n)));
        if of(&self.at) || self.at == Spot::Back(n) {
            self.at = Spot::Question(Key::Change(new));
        }
        if yes {
            self.words.failed = None;
        }
    }
}

impl App {
    /// Scripts and stages that were proposed in the place of others get their row; the open one stays
    /// as it is until the owner looks at what is new.
    pub(super) fn scripts_sync(&mut self) {
        let Some(p) = &self.lists.page else { return };
        let Some(read) = &p.read else { return };
        let held = |n: u64| self.held(&Key::Change(n)).is_some();
        let next: Vec<(u64, u64)> = (p.changes.iter())
            .filter_map(|n| Some((*n, successor(read, *n)?)))
            .filter(|(n, _)| !held(*n))
            .collect();
        for (n, new) in next {
            let p = self.page();
            if p.open_question() != Some(&Key::Change(n)) {
                let there = p.at == Spot::Question(Key::Change(n)) || p.at == Spot::Back(n);
                let look = there && p.scripts.refused.contains_key(&n) && p.open.is_none();
                p.in_its_place(n, new);
                if look {
                    self.open_question(Key::Change(new), Instant::now());
                }
            } else if matches!(
                p.at,
                Spot::Question(_) | Spot::Choice(_, 1) | Spot::Script(_)
            ) {
                p.at = Spot::New(n);
                p.digit = None;
            }
        }
        // A yes that was not taken, as the check found something else meanwhile.
        let p = self.page();
        let read = p.read.as_ref().expect("it was read");
        let now = read.now;
        let other = |(n, shown): (&u64, &Value)| {
            let c = read.whole.changes.get(n)?;
            (!c.open() || c.asks() != *shown).then(|| (*n, c.open()))
        };
        let other: Vec<_> = p.scripts.refused.iter().filter_map(other).collect();
        for (n, open) in other {
            let p = self.page();
            p.scripts.refused.remove(&n);
            if !open {
                continue;
            }
            let had = Had {
                script: None,
                at: now,
                yes: true,
                same: true,
            };
            p.scripts.had.insert(n, had);
            p.words.failed = None;
            if p.open.is_none() && p.at == Spot::Question(Key::Change(n)) {
                self.open_question(Key::Change(n), Instant::now());
            }
        }
        // What is open may say something else now: a press meant for what was there is none.
        let p = self.page();
        let key = p.open_question().cloned();
        let Some(Key::Change(n)) = key else { return };
        let now = p.read.as_ref().and_then(|r| r.whole.changes.get(&n));
        let now = now.map(Change::asks);
        let drawn = p.view.drawn.borrow().clone();
        if drawn.is_some_and(|(m, was)| m == n && now.is_some_and(|now| now != was)) {
            p.came_up = Some(Instant::now());
            if p.at == Spot::Choice(Key::Change(n), 1) {
                p.at = Spot::Question(Key::Change(n));
                p.digit = None;
            }
        }
    }

    /// The yes to `key`, which was `shown`, was not taken.
    pub(super) fn yes_refused(&mut self, list: &str, key: &Key, shown: &Value) {
        let page = self.lists.page.as_mut().filter(|p| p.list == list);
        if let (Some(p), Key::Change(n)) = (page, key) {
            p.scripts.refused.insert(*n, shown.clone());
        }
    }

    /// The change that an answer to `n` is to: a no holds also for what took its place meanwhile.
    pub(super) fn answers_to(&mut self, n: u64) -> u64 {
        let next = self.page_read().and_then(|r| successor(r, n));
        let Some(new) = next else { return n };
        let p = self.page();
        p.in_its_place(n, new);
        p.open = Some(Open::Question(Key::Change(new)));
        new
    }

    /// `enter` on something about a script.
    pub(super) fn do_script(&mut self, at: Spot, now: Instant) -> Action {
        let change = |a: &App, n: u64| {
            let c = a.change(n)?;
            match &c.what {
                What::Check { name, script, .. } => Some((name.clone(), script.clone())),
                _ => None,
            }
        };
        match at {
            Spot::Script(n) => {
                if let Some((step, script)) = change(self, n) {
                    self.page().scripts.reader = Some(Reader::new(&step, &script, true));
                }
            }
            Spot::Wrote(n) => {
                self.page().toggle(super::Fold::Wrote);
                self.page().at = Spot::Wrote(n);
            }
            Spot::New(n) => {
                let next = self.page_read().and_then(|r| successor(r, n));
                if let Some(new) = next {
                    let p = self.page();
                    p.in_its_place(n, new);
                    self.open_question(Key::Change(new), now);
                }
            }
            Spot::Ways => {
                let p = self.page();
                p.behind = Some(Behind {
                    ways: true,
                    area: None,
                    step: None,
                    open: p.open.take(),
                    top: p.view.top.replace(0),
                });
                p.view.anchor.replace(None);
                let read = p.read.as_ref();
                let first = read.and_then(|r| {
                    let mut stages = r.whole.about.stages.iter();
                    stages.find(|s| r.whole.about.checks.contains_key(&s.name))
                });
                p.at = first.map_or(Spot::Nowhere, |s| Spot::Way(s.name.clone()));
            }
            Spot::Way(step) => {
                if let Some(b) = self.page().behind.as_mut() {
                    b.step = (b.step.as_ref() != Some(&step)).then_some(step);
                }
            }
            Spot::ReadWay(step) => {
                let read = self.page_read();
                let script = read.and_then(|r| r.whole.about.checks.get(&step));
                if let Some(script) = script.map(|c| c.script.clone()) {
                    self.page().scripts.reader = Some(Reader::new(&step, &script, false));
                }
            }
            Spot::EndWay(step) => {
                let p = self.page();
                p.at = Spot::Way(step.clone());
                let body = json!({ "name": step });
                return p.set("checks/end".into(), body, "Not taken back", now);
            }
            _ => {}
        }
        self.page().view.loose.set(false);
        Action::None
    }

    pub(super) fn reads_script(&self) -> bool {
        let page = self.lists.page.as_ref();
        page.is_some_and(|p| p.scripts.reader.is_some())
    }

    /// A key while a script has the whole window.
    pub(super) fn reader_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let page = usize::from(self.page().view.size.get().1).saturating_sub(6);
        let page = page.max(1) as isize;
        let p = self.page();
        p.note = None;
        let Some(r) = &p.scripts.reader else {
            return Action::None;
        };
        let by = match key.code {
            KeyCode::Char('c') if ctrl => return self.interrupt(now),
            KeyCode::Down => 1,
            KeyCode::Up => -1,
            KeyCode::PageDown | KeyCode::Char(' ') => page,
            KeyCode::PageUp => -page,
            KeyCode::Home => isize::MIN,
            KeyCode::Enter if !r.ends.get() => page,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Left => {
                p.scripts.reader = None;
                // The frame says something else now: that takes a look of its own.
                p.came_up = Some(now);
                return Action::None;
            }
            _ => return Action::None,
        };
        r.top.set(r.top.get().saturating_add_signed(by));
        Action::None
    }

    pub(super) fn reader_mouse(&mut self, kind: MouseEventKind) {
        let r = self.page().scripts.reader.as_ref().expect("it is open");
        let by = match kind {
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::ScrollUp => -3,
            _ => return,
        };
        r.top.set(r.top.get().saturating_add_signed(by));
    }
}

/// The line under a script that has the whole window: what the keys do.
pub(super) fn reader_foot(r: &Reader, width: usize) -> Line<'static> {
    let (left, right) = match (r.ends.get(), r.asked) {
        (false, true) => ("↓ or PgDn to read on", "esc back to the change "),
        (false, false) => ("↓ or PgDn to read on", "esc back "),
        (true, true) => ("enter back to the change, where the yes is", ""),
        (true, false) => ("enter back", ""),
    };
    let grey = |t: String| vec![ratatui::text::Span::styled(t, super::super::ui::grey())];
    super::rows::ends(grey(format!("  {left}")), grey(right.into()), width)
}

impl App {
    /// The choice `picked` of the open change `n`, as its frame says it.
    pub(super) fn says(&self, n: u64, picked: usize) -> Option<String> {
        let (page, read) = (self.lists.page.as_ref()?, self.page_read()?);
        let c = read.whole.changes.get(&n)?;
        let now = Instant::now();
        let b = super::rows::Builder::new(self, page, read, (0, 0, 0), now, read.now);
        b.offers(c).get(picked.checked_sub(1)?).cloned()
    }
}
