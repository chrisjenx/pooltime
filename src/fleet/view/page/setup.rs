//! The page that an assistant proposes when it is set up (#658), for the owner to read, change and
//! approve: it stands in the place of the list's page until they said yes.
//!
//! Their yes is to what was on the screen: it goes with the page exactly as it came, and only once how
//! work gets done and all the levels were in view. What can't all be shown takes no yes.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde::Deserialize;
use serde_json::{json, Value};

use super::super::app::{edit_op, is_newline, within, Action, App};
use super::super::input::Input;
use super::super::ui::{grey, AMBER, RED};
use super::data::{Offered, Read};
use super::draw::{failed, scroll, Layout};
use super::keys::only_a_number;
use super::rows::{ends, Builder, Row};
use super::{not_taken, Do, Page, Spot, SAID_FOR, TOO_SOON};
use crate::fleet::list::levels::{Area, Level};
use crate::fleet::list::setup::{is_a_kind, is_a_name, Found, Seen};
use crate::fleet::list::{Message, Running, Stage, MAX_TEXT};
use crate::fleet::retry;

/// How often a set-up is looked at whose state can change without the list.
const LOOK: Duration = Duration::from_secs(5);

/// How far the set-up of a list is.
#[derive(Clone, Debug, PartialEq)]
pub enum How {
    /// It reads, or looks again at what the owner said is wrong; and why that takes longer.
    Reading(Option<String>),
    Ready(Box<Ready>),
    Failed(String),
    /// They said yes; and why it doesn't work yet.
    Approved(Option<String>),
    /// Something that this version can't show whole.
    Newer,
}

/// The page that waits for the yes.
#[derive(Clone, Debug, PartialEq)]
pub struct Ready {
    /// Just as it came: the yes is to this.
    pub raw: Value,
    pub its: Proposed,
}

/// What is on it. A field that this version doesn't know would be approved unseen, so it takes none.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposed {
    pub how: String,
    pub stages: Vec<Stage>,
    pub levels: Vec<Pick>,
    pub from: String,
    pub found: Vec<Found>,
    pub sessions: Vec<Seen>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pick {
    pub area: Area,
    #[serde(rename = "name")]
    _name: String,
    pub level: Level,
    #[serde(rename = "does")]
    _does: String,
    pub why: String,
    /// The owner had set it before.
    pub kept: bool,
    #[serde(default)]
    pub suggests: Option<Suggests>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suggests {
    pub level: Level,
    #[serde(rename = "does")]
    _does: String,
}

/// What the owner says to it.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Yes(Value),
    Wrong(Value),
    /// Start again: it failed.
    Again(Value),
}

/// What they changed and wrote on it. It stays when the page is left.
#[derive(Default)]
pub(super) struct Draft {
    /// The levels they set, each with what it lets the assistant do as they were shown it.
    chosen: BTreeMap<Area, (Level, String)>,
    wrong: Input,
    /// Words that may have arrived, and the id they went under.
    retry: Option<(String, String)>,
    /// The page that was here when they saw it last.
    saw: Option<Value>,
}

impl Draft {
    /// What went is there: what they wrote since stays.
    fn said(&mut self) {
        let went = self.retry.take();
        if went.is_some_and(|(text, _)| text == self.wrong.text.trim()) {
            self.wrong = Input::default();
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.chosen.is_empty() && self.wrong.is_empty()
    }
}

#[derive(Default)]
pub(super) struct State {
    /// The area whose levels are open.
    pub(super) open: Option<Area>,
    /// What of the page was in view so far, and whether all was that has to be.
    seen: RefCell<HashSet<String>>,
    read_all: Cell<bool>,
    /// Something they said is on its way, or in the list of that `rev`.
    sent: Option<Option<u64>>,
    /// The page is another than the one they saw before.
    anew: Option<&'static str>,
    /// The last thing they said got no answer: whether it arrived, the list says.
    lost: bool,
    /// When it was last read.
    at: Option<Instant>,
}

/// What of a page has to have been in view before a yes counts.
pub(super) struct Saw {
    now: Vec<String>,
    all: Vec<String>,
}

impl State {
    pub(super) fn saw(&self, s: Saw) {
        let mut seen = self.seen.borrow_mut();
        seen.extend(s.now);
        self.read_all.set(s.all.iter().all(|f| seen.contains(f)));
    }
}

impl How {
    /// `setup` of a list; `None` for one that wasn't set up.
    pub fn of(v: &Value) -> Option<How> {
        let text = |k: &str| v[k].as_str().map(str::to_owned);
        Some(match v.as_object()?.get("state")?.as_str()? {
            "reading" => How::Reading(text("why")),
            "failed" => How::Failed(text("why").unwrap_or_default()),
            "approved" => How::Approved(text("waits")),
            "ready" => {
                let raw = v["page"].clone();
                match Proposed::deserialize(&raw).ok().filter(Proposed::is_known) {
                    Some(its) => How::Ready(Box::new(Ready { raw, its })),
                    None => How::Newer,
                }
            }
            _ => How::Newer,
        })
    }

    pub fn waits(&self) -> Option<&str> {
        match self {
            How::Approved(waits) => waits.as_deref(),
            _ => None,
        }
    }
}

impl Proposed {
    /// All of it can be shown for what it is: each area once, and nothing in a stage that this version
    /// doesn't know.
    fn is_known(&self) -> bool {
        let areas = self.levels.iter().map(|p| p.area);
        let shows = |s: &Stage| {
            let kinds = s.kinds.iter().all(|k| is_a_kind(k));
            s.more.is_empty() && is_a_name(&s.name) && kinds
        };
        areas.eq(Area::ALL) && self.stages.iter().all(shows)
    }
}

/// Its set-up, while that isn't approved.
fn setting_up(read: &Read) -> Option<&How> {
    let how = read.setup.as_ref()?;
    let on = read.whole.about.running == Running::SettingUp;
    (on && !matches!(how, How::Approved(_))).then_some(how)
}

/// What the owner said is wrong with the page, as long as no other came.
pub(super) fn said_of(read: &Read) -> Option<&str> {
    let of_page =
        |m: &&Message| m.sorted_at.is_none() && m.more.get("of_page") == Some(&json!(true));
    let all = read.whole.messages.values();
    all.rev().find(of_page).map(|m| m.text.as_str())
}

/// Whether the list has what they said under `id`.
fn has_said(read: &Read, id: &str) -> bool {
    let end = format!(":{id}");
    let mut keys = read.whole.messages.values().filter_map(|m| m.key.as_ref());
    keys.any(|k| k.ends_with(&end))
}

impl Page {
    /// Whether the list shows that `ask` arrived.
    fn has_done(&self, ask: &Ask) -> bool {
        let Some(read) = &self.read else {
            return false;
        };
        match ask {
            Ask::Yes(_) => matches!(read.setup, Some(How::Approved(_))),
            Ask::Wrong(v) => v["send_id"].as_str().is_some_and(|id| has_said(read, id)),
            Ask::Again(_) => !matches!(read.setup, Some(How::Failed(_))),
        }
    }

    /// The set-up that is shown in the place of the list.
    pub(super) fn setting_up(&self) -> Option<&How> {
        setting_up(self.read.as_ref()?)
    }

    fn ready(&self) -> Option<&Ready> {
        match self.setting_up()? {
            How::Ready(r) => Some(r),
            _ => None,
        }
    }

    /// Whether to look again though the list says nothing new: some of this changes with time alone.
    pub(super) fn setup_asks(&self, now: Instant) -> bool {
        let how = self.read.as_ref().and_then(|r| r.setup.as_ref());
        let changes = match how {
            Some(How::Reading(_)) => true,
            Some(how) => how.waits().is_some(),
            None => false,
        };
        changes && !within(self.setup.at, now, LOOK)
    }

    /// The level that `pick`'s area gets with a yes, and whether the owner set it here to another than
    /// is proposed.
    pub(super) fn level_now(&self, pick: &Pick) -> (Level, bool) {
        match self.words.setup.chosen.get(&pick.area) {
            Some((l, _)) => (*l, *l != pick.level),
            None => (pick.level, false),
        }
    }

    /// The levels that aren't as `its` proposes them.
    fn changed<'a>(
        &'a self,
        its: &'a Proposed,
    ) -> impl Iterator<Item = (&'a Area, &'a (Level, String))> {
        let all = self.words.setup.chosen.iter();
        all.filter(|(a, (l, _))| its.levels.iter().any(|p| p.area == **a && p.level != *l))
    }

    /// Whether the cursor is where they write what is wrong.
    pub(super) fn writes_wrong(&self) -> bool {
        self.ready().is_some() && self.at == Spot::Wrong && self.setup.sent.is_none()
    }

    pub(super) fn wrong(&self) -> &Input {
        &self.words.setup.wrong
    }

    /// The levels of `area` that they can pick here. More money takes a limit, which comes later.
    pub(super) fn can_pick(&self, area: Area) -> Vec<Offered> {
        let Some(read) = &self.read else {
            return Vec::new();
        };
        let most = read.whole.level(Area::Money);
        let all = read.offered.get(&area).cloned().unwrap_or_default();
        let can = |o: &Offered| area != Area::Money || o.level <= most;
        all.into_iter().filter(can).collect()
    }

    /// A new page, or none any more: the cursor stands on nothing that could be pressed by mistake.
    fn setup_anew(&mut self, now: Instant) {
        self.setup = State {
            at: Some(now),
            ..State::default()
        };
        self.unfolded.clear();
        self.at = Spot::Area(Area::Merge);
        self.came_up = Some(now);
        self.view.top.set(0);
        self.view.anchor.replace(None);
        self.view.loose.set(false);
    }

    fn setup_note(&mut self, text: &str, now: Instant) -> Action {
        self.note(text, now);
        Action::None
    }

    fn say(&mut self, ask: Ask) -> Action {
        self.setup.sent = Some(None);
        self.words.failed = None;
        Action::Page(Do::Setup {
            list: self.list.clone(),
            ask,
        })
    }

    /// Their yes, to the page as it stands on the screen.
    fn approve(&mut self, now: Instant) -> Action {
        let Some(ready) = self.ready() else {
            return Action::None;
        };
        if within(self.came_up, now, TOO_SOON) {
            return self.setup_note("not approved: enter again", now);
        }
        if !self.wrong().is_empty() {
            let text = "not approved: you wrote that something is wrong. Send that, or clear it";
            return self.setup_note(text, now);
        }
        if !self.setup.read_all.get() {
            let text = "not approved: go through the page first (↑ ↓, or a larger window)";
            return self.setup_note(text, now);
        }
        let levels: Vec<Value> = self
            .changed(&ready.its)
            .map(|(a, (level, does))| json!({ "area": a, "level": level, "does": does }))
            .collect();
        let body = json!({ "shown": ready.raw, "levels": levels });
        self.say(Ask::Yes(body))
    }

    /// What they wrote is wrong with it.
    fn say_wrong(&mut self, now: Instant) -> Action {
        let text = self.wrong().text.trim().to_owned();
        if text.is_empty() {
            return Action::None;
        }
        if only_a_number(&text) {
            let text = "not sent: a number alone says too little. Add a word to it";
            return self.setup_note(text, now);
        }
        if text.len() > MAX_TEXT {
            return self.setup_note("not sent: that is too long for one message", now);
        }
        // Words that may have arrived go under the id they had: they are kept once.
        let before = self.words.setup.retry.take().filter(|(t, _)| *t == text);
        let id = before.map_or_else(|| crate::util::random_hex(16), |(_, id)| id);
        self.words.setup.retry = Some((text.clone(), id.clone()));
        self.say(Ask::Wrong(json!({ "text": text, "send_id": id })))
    }

    fn open_area(&mut self, area: Area, now: Instant) {
        let Some(pick) = self
            .ready()
            .and_then(|r| r.its.levels.iter().find(|p| p.area == area))
        else {
            return;
        };
        let is = self.level_now(pick).0;
        self.setup.open = Some(area);
        self.came_up = Some(now);
        self.go(Spot::Level(area, is));
    }

    fn close_area(&mut self) {
        if let Some(a) = self.setup.open.take() {
            self.go(Spot::Area(a));
        }
    }

    /// Put `area` at `level`: that counts with their yes, and not before.
    fn choose(&mut self, area: Area, level: Level, now: Instant) -> Action {
        let can = self.can_pick(area).into_iter().find(|o| o.level == level);
        let pick = self.ready().map(|r| r.its.levels.iter());
        let pick = pick.and_then(|mut all| all.find(|p| p.area == area));
        let (Some(o), Some(pick)) = (can, pick) else {
            return Action::None;
        };
        let (is, proposed) = (self.level_now(pick).0, pick.level);
        if level != is {
            if within(self.came_up, now, TOO_SOON) {
                return self.setup_note("not set: enter again", now);
            }
            if self.view.cut.get() {
                return self.setup_note("not set: it takes a larger window", now);
            }
            let chosen = &mut self.words.setup.chosen;
            match level == proposed {
                true => chosen.remove(&area),
                false => chosen.insert(area, (level, o.does)),
            };
        }
        self.close_area();
        Action::None
    }

    /// `enter`, or a click, where the cursor is.
    fn setup_do(&mut self, now: Instant) -> Action {
        match self.at.clone() {
            Spot::Area(a) => self.open_area(a, now),
            Spot::Level(a, l) => return self.choose(a, l, now),
            Spot::Fold(f) => self.toggle(f),
            Spot::Approve => return self.approve(now),
            Spot::Wrong => return self.say_wrong(now),
            _ => {}
        }
        self.view.loose.set(false);
        Action::None
    }

    fn setup_number(&mut self, n: usize) {
        let to = match (self.setup.open, n) {
            (Some(a), _) => {
                let its = n
                    .checked_sub(1)
                    .and_then(|i| self.can_pick(a).get(i).cloned());
                its.map(|o| Spot::Level(a, o.level))
            }
            (None, 1) => Some(Spot::Approve),
            (None, 2) => Some(Spot::Wrong),
            _ => None,
        };
        if let Some(to) = to {
            self.go(to);
        }
    }

    /// What the keys do now, in the longest words first.
    fn setup_says(&self) -> Vec<String> {
        let all = |t: &[&str]| t.iter().map(|t| (*t).to_owned()).collect();
        let Some(ready) = self.ready() else {
            return match self.setting_up() {
                Some(How::Failed(_)) => all(&[
                    "enter to start it again · ctrl+x to drop it · esc to go back",
                    "enter to start it again · esc to go back",
                ]),
                Some(How::Reading(_)) => all(&["esc to go back · ctrl+x to stop reading"]),
                _ => all(&["esc to go back"]),
            };
        };
        if self.setup.sent.is_some() {
            return all(&["on its way… · esc to go back"]);
        }
        match &self.at {
            Spot::Level(a, _) if self.can_pick(*a).len() < 2 => all(&["esc to close"]),
            Spot::Level(..) => all(&["↑/↓ to choose · enter to set · esc to cancel"]),
            Spot::Fold(f) => {
                let does = match self.unfolded.contains(f) {
                    true => "collapse",
                    false => "expand",
                };
                vec![
                    format!("↑/↓ to choose · enter to {does} · tab to answer · esc to go back"),
                    format!("enter to {does} · tab to answer · esc: back"),
                    format!("enter to {does}"),
                ]
            }
            Spot::Approve => {
                let n = self.changed(&ready.its).count();
                let with = match n {
                    0 => String::new(),
                    1 => " with your change".into(),
                    _ => " with your changes".into(),
                };
                vec![
                    format!("enter to approve it{with} and start · esc to go back, the page stays"),
                    format!("enter to approve it{with} and start · esc to go back"),
                    "enter to approve and start".into(),
                ]
            }
            Spot::Wrong if self.wrong().is_empty() => all(&[
                "type what is wrong, then enter: it corrects the page · esc to go back",
                "type what is wrong, then enter",
            ]),
            Spot::Wrong => all(&[
                "enter to tell it · ctrl+j for a new line · esc keeps it for later",
                "enter to tell it · esc keeps it for later",
                "enter to tell it",
            ]),
            _ => all(&[
                "↑/↓ to choose · enter to change the level · tab to answer · esc to go back, the page stays",
                "↑/↓ to choose · enter to change the level · tab to answer · esc to go back",
                "enter to change · tab to answer · esc: back",
                "enter to change",
            ]),
        }
    }
}

impl App {
    /// The list was read, and `was` what it was before. Whether its own page begins now.
    pub(super) fn setup_came(&mut self, was: Option<&Read>, now: Instant) -> bool {
        let p = self.page();
        p.setup.at = Some(now);
        let before = was.and_then(setting_up).cloned();
        let Some(how) = p.setting_up().cloned() else {
            if before.is_some() {
                if p.setup.lost {
                    p.words.failed = None;
                }
                p.setup_anew(now);
                p.words.setup = Draft::default();
                p.at = Spot::Nowhere;
            }
            return was.is_none() || before.is_some();
        };
        let read = p.read.as_ref().expect("it was just read");
        // A level counts as they were shown it. What is proposed for it later changes nothing about it.
        let mut chosen = std::mem::take(&mut p.words.setup.chosen);
        chosen.retain(|a, (l, does)| read.does(*a, *l).is_some_and(|o| o.does == *does));
        // Words that were thought lost may be there.
        let id = p.words.setup.retry.as_ref().map(|(_, id)| id.clone());
        let arrived = id.is_some_and(|id| has_said(read, &id));
        let rev = read.rev;
        p.words.setup.chosen = chosen;
        if arrived {
            p.words.setup.said();
        }
        if before.as_ref() != Some(&how) {
            if p.setup.lost {
                p.words.failed = None;
            }
            let corrected = was.is_some_and(|r| said_of(r).is_some());
            p.setup_anew(now);
            let saw = p.words.setup.saw.take();
            if let How::Ready(r) = &how {
                p.words.setup.saw = Some(r.raw.clone());
            }
            p.setup.anew = match (&before, &how) {
                (Some(How::Reading(_)), How::Ready(_)) if corrected => {
                    Some("It corrected the page: read it again.")
                }
                (Some(How::Ready(_)), How::Ready(_)) => Some("The page changed: read it again."),
                (None, How::Ready(r)) if saw.is_some_and(|s| s != r.raw) => {
                    Some("The page changed: read it again.")
                }
                _ => None,
            };
        } else if matches!(p.setup.sent, Some(Some(sent)) if sent <= rev) {
            p.setup.sent = None;
        }
        false
    }

    /// What came of something the owner said to the page.
    pub(in crate::fleet::view) fn setup_told(
        &mut self,
        list: &str,
        ask: &Ask,
        got: anyhow::Result<u64>,
        now: Instant,
    ) {
        self.lists_changed();
        let open = self.lists.page.as_ref().is_some_and(|p| p.list == list);
        let not = match ask {
            Ask::Yes(_) => "Not approved",
            Ask::Wrong(_) => "Not sent",
            Ask::Again(_) => "Not started",
        };
        let e = match got {
            Ok(rev) => {
                if let Ask::Wrong(_) = ask {
                    self.words_of(list).setup.said();
                }
                if let Some(p) = self.lists.page.as_mut().filter(|_| open) {
                    // Until the list says so itself; it may have by now.
                    let there = p.read.as_ref().is_some_and(|r| r.rev >= rev);
                    p.setup.sent = p.setup.sent.and((!there).then_some(Some(rev)));
                }
                return;
            }
            Err(e) => e,
        };
        // Of a gateway's error nobody knows whether it arrived. Only a start says with one why it failed.
        let sure = matches!(ask, Ask::Again(_)) || not_taken(&e).is_some();
        let refused = retry::refused(&e).filter(|_| sure);
        // Its answer was lost, not what they said.
        let page = self.lists.page.as_ref().filter(|_| open);
        if refused.is_none() && page.is_some_and(|p| p.has_done(ask)) {
            return;
        }
        let other = matches!(ask, Ask::Yes(_)) && refused.is_some_and(|r| r.status.as_u16() == 409);
        let text = match refused {
            _ if other => format!("{not}: the page changed meanwhile. Look at it again."),
            Some(r) => format!("{not}: {}.", r.message.trim_end_matches('.')),
            None if open => {
                "Not confirmed: the fleet server doesn't answer. Enter tries again.".into()
            }
            None => {
                "Not confirmed: the fleet server doesn't answer. Look at the page again.".into()
            }
        };
        let lost = refused.is_none();
        self.words_of(list).failed = Some(text.clone());
        match self.lists.page.as_mut().filter(|_| open) {
            Some(p) => {
                (p.setup.sent, p.setup.lost) = (None, lost);
                if other && p.setting_up().is_some() {
                    p.setup.open = None;
                    p.at = Spot::Area(Area::Merge);
                }
            }
            None => self.set_status(text, true, now),
        }
    }

    pub(super) fn setup_paste(&mut self, text: &str) {
        let p = self.page();
        if p.at == Spot::Wrong && p.setup.sent.is_none() {
            p.words.failed = None;
            p.words.setup.wrong.paste(text, false);
        }
    }

    pub(super) fn setup_mouse(
        &mut self,
        kind: MouseEventKind,
        at: Option<Spot>,
        now: Instant,
    ) -> Action {
        let p = self.page();
        match kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                p.wheel(kind == MouseEventKind::ScrollDown);
            }
            MouseEventKind::Down(MouseButton::Left) if p.setup.sent.is_none() => {
                let Some(spot) = at else {
                    return Action::None;
                };
                p.go(spot.clone());
                // What counts takes `enter`: a click is soon done.
                if matches!(spot, Spot::Area(_) | Spot::Fold(_)) {
                    return p.setup_do(now);
                }
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn setup_key(&mut self, key: KeyEvent, now: Instant) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let p = self.page();
        let ready = p.ready().is_some();
        let writes = p.writes_wrong();
        let typed = writes && !p.wrong().is_empty();
        if key.code == KeyCode::Char('c') && ctrl {
            if !typed {
                return self.interrupt(now);
            }
            p.words.setup.wrong.clear();
            return Action::None;
        }
        (p.note, p.words.failed, p.setup.anew) = (None, None, None);
        let left = key.code == KeyCode::Left && !typed && !ctrl && !alt;
        if key.code == KeyCode::Esc || left {
            if typed {
                p.go(Spot::Area(Area::Merge));
            } else if p.setup.open.is_some() {
                p.close_area();
            } else {
                self.leave_page();
            }
            return Action::None;
        }
        if p.setup.sent.is_some() {
            return Action::None;
        }
        if !ready {
            if key.code == KeyCode::Char('x') && ctrl {
                let list = p.list.clone();
                if !self.ask_to_stop_list(&list, now) && !self.can_check() {
                    self.page()
                        .note("not stopped: the fleet server is too old for that", now);
                }
                return Action::None;
            }
            let failed = matches!(p.setting_up(), Some(How::Failed(_)));
            return match &p.read {
                Some(r) if failed && key.code == KeyCode::Enter => {
                    let body = json!({ "profile": r.profile, "project": r.project, "again": true });
                    p.say(Ask::Again(body))
                }
                _ => Action::None,
            };
        }
        if writes {
            let input = &mut p.words.setup.wrong;
            if is_newline(key) {
                input.insert('\n');
                return Action::None;
            }
            if key.code == KeyCode::Enter && input.continue_line() {
                return Action::None;
            }
        }
        match key.code {
            KeyCode::Enter => return p.setup_do(now),
            KeyCode::Up | KeyCode::Down if ctrl || alt => p.jump(key.code == KeyCode::Down),
            KeyCode::Up | KeyCode::Down => {
                let down = key.code == KeyCode::Down;
                let room = usize::from(p.view.size.get().0).saturating_sub(12);
                let input = &mut p.words.setup.wrong;
                let inside = typed
                    && match down {
                        true => input.down(room),
                        false => input.up(room),
                    };
                if !inside {
                    p.step(if down { 1 } else { -1 });
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => p.wheel(key.code == KeyCode::PageDown),
            // From the page to its answers, and back.
            KeyCode::Tab if p.setup.open.is_none() => p.go(match p.at {
                Spot::Approve | Spot::Wrong => Spot::Area(Area::Merge),
                _ => Spot::Approve,
            }),
            KeyCode::Char(c) if writes && !ctrl && !alt => p.words.setup.wrong.insert(c),
            KeyCode::Char(c) if !ctrl && !alt => {
                if let Some(n) = c.to_digit(10) {
                    p.setup_number(n as usize);
                }
            }
            _ if writes => {
                if let Some(op) = edit_op(key) {
                    op(&mut p.words.setup.wrong);
                }
            }
            _ => {}
        }
        Action::None
    }
}

/// How many columns stay free on each side.
fn margin(width: usize) -> usize {
    match width {
        0..50 => 0,
        50..80 => 1,
        _ => 2,
    }
}

fn blank() -> Row {
    Row::plain(Line::default())
}

/// The page of a set-up in a window of `area`.
pub(super) fn layout(
    app: &App,
    page: &Page,
    how: &How,
    area: Rect,
    now: Instant,
    at: u64,
) -> Layout {
    let read = page.read.as_ref().expect("its set-up was read");
    let (width, height) = (usize::from(area.width), usize::from(area.height));
    page.view.size.set((area.width, area.height));
    let side = margin(width);
    let inner = width.saturating_sub(2 * side);
    let builder = |room: usize| Builder::new(app, page, read, (inner, room, height), now, at);

    let mut failed = failed(page, inner);
    if let Some(text) = page.setup.anew.filter(|_| failed.is_empty()) {
        failed.push(Line::styled(
            format!("  {text}"),
            Style::new().fg(Color::White),
        ));
    }
    let after = match how {
        How::Ready(_) if page.setup.open.is_none() => builder(0).setup_answers(),
        _ => Vec::new(),
    };
    // The title, the hint, and a row over each of the page, the answers and the hint.
    let around = 5 - usize::from(after.is_empty()) + failed.len() + after.len();
    let room = height.saturating_sub(around);
    let (rows, facts) = match (how, page.setup.open) {
        (How::Ready(r), Some(a)) => (builder(room).setup_levels(&r.its, a), Vec::new()),
        (How::Ready(r), None) => builder(room).setup_page(&r.its),
        (how, _) => (builder(room).setup_reads(how), Vec::new()),
    };
    let mut top = scroll(page, &rows, room);
    // With the cursor on the first row there is, all that is over it is of interest.
    let first = rows.iter().position(|r| r.spot.is_some());
    let on_first = first.is_some_and(|i| i < room && rows[i].spot.as_ref() == Some(&page.at));
    if on_first && !page.view.loose.get() {
        top = 0;
        page.view.top.set(0);
        let y = first.unwrap_or(0) as isize;
        page.view.anchor.replace(Some((page.at.clone(), y)));
    }
    // The first part goes as a whole: what is left of it would say nothing.
    let part = 1 + rows.iter().position(|r| r.line.width() == 0).unwrap_or(0);
    let its = rows.iter().position(|r| r.spot.as_ref() == Some(&page.at));
    let cut = top > 0 && top < part && !facts.is_empty();
    if cut && !page.view.loose.get() && its.is_none_or(|i| i >= part) {
        top = part;
    }
    let shown = (top, (top + room).min(rows.len()));

    let more = |n: usize, sign: &str| match n {
        0 => Line::default(),
        1 => Line::styled(format!("{sign} 1 more line"), grey()),
        n => Line::styled(format!("{sign} {n} more lines"), grey()),
    };
    let mut all: Vec<Row> = Vec::new();
    if rows.len() < room {
        all.push(blank());
    }
    all.push(Row::plain(head(app, read, how, inner, at)));
    let trouble = match app.connected {
        true => page.trouble.as_deref(),
        false => Some("The fleet server doesn't answer."),
    };
    all.push(Row::plain(match trouble {
        Some(why) => Line::styled(super::super::news::cut(why, inner), amber()),
        None => more(top, "↑"),
    }));
    all.extend(rows[shown.0..shown.1].iter().cloned());
    all.push(Row::plain(more(rows.len() - shown.1, "↓")));
    if !after.is_empty() {
        all.extend(failed.into_iter().map(Row::plain));
        all.extend(after.iter().cloned());
        all.push(blank());
    } else {
        all.extend(failed.into_iter().map(Row::plain));
    }
    all.push(Row::plain(hint(app, page, inner, now)));
    // However small the window is, what the keys do is on it.
    let over = all.len().saturating_sub(height);
    let from = all.len() - 1 - over.min(all.len() - 1);
    all.drain(from..all.len() - 1);

    let in_view = |(i, _): &&(usize, String)| (shown.0..shown.1).contains(i);
    let saw = Saw {
        now: match over {
            0 => facts.iter().filter(in_view).map(|f| f.1.clone()).collect(),
            _ => Vec::new(),
        },
        all: facts.iter().map(|f| f.1.clone()).collect(),
    };
    let indent = |mut r: Row| {
        r.line.spans.insert(0, Span::raw(" ".repeat(side)));
        r
    };
    let all: Vec<Row> = all.into_iter().map(indent).collect();
    let mut cursor = all.iter().enumerate();
    let cursor = cursor.find_map(|(i, r)| Some((i, r.cursor? + side)));
    let mut spots: Vec<Option<Spot>> = all.iter().map(|r| r.spot.clone()).collect();
    spots.resize(height, None);
    Layout {
        links: Vec::new(),
        lines: all.into_iter().map(|r| r.line).collect(),
        cursor,
        spots,
        shown,
        rows,
        after,
        saw: matches!(how, How::Ready(_))
            .then_some(saw)
            .filter(|s| !s.all.is_empty()),
        reads: None,
        prompt: None,
        now,
    }
}

fn amber() -> Style {
    Style::new().fg(AMBER)
}

fn head(app: &App, read: &Read, how: &How, width: usize, at: u64) -> Line<'static> {
    let title = read.title();
    let title = match title.to_lowercase().contains("assistant") {
        true => title,
        false => format!("Assistant for {title}"),
    };
    if let (How::Reading(None), Some(since)) = (how, read.reads_since) {
        let on = super::data::assistant(app, read).map(|s| format!("{} · ", s.machine));
        let age = super::super::model::age(at, Some(since));
        let says = format!("{}reading for {age}", on.unwrap_or_default());
        let title = vec![Span::styled(title, super::rows::bold())];
        return ends(title, vec![Span::styled(says, grey())], width);
    }
    let says = match how {
        How::Newer | How::Failed(_) => "",
        _ if width < 54 => "not approved yet",
        _ => "nothing starts until you approve",
    };
    let bold = super::rows::bold();
    ends(
        vec![Span::styled(title, bold)],
        vec![Span::styled(says, amber())],
        width,
    )
}

fn hint(app: &App, page: &Page, width: usize, now: Instant) -> Line<'static> {
    use unicode_width::UnicodeWidthStr;
    let note = page.note.as_ref();
    if let Some((text, _)) = note.filter(|(_, at)| within(Some(*at), now, SAID_FOR)) {
        let text = super::super::news::cut(text, width);
        return Line::styled(text, Style::new().fg(Color::White));
    }
    if let Some(s) = app.status_now(now) {
        let style = if s.error {
            Style::new().fg(RED)
        } else {
            grey()
        };
        return Line::styled(s.text.clone(), style);
    }
    let all = page.setup_says();
    let fits = all.iter().find(|t| t.width() <= width).or(all.last());
    Line::styled(fits.cloned().unwrap_or_default(), grey())
}
