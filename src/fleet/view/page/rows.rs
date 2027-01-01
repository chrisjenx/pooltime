//! The page's lines, from the top: the questions, what came since the owner was last here, what they
//! asked for, and one line each for the rest.

mod decides;
mod scripts;
mod setup;

use std::time::Instant;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::allow::Drawn;
use super::super::app::App;
use super::super::input::Input;
use super::super::model::{age, plain, row_age, summary, work_group, wrap, Group as Work};
use super::super::news::cut;
use super::super::ui::{grey, AMBER, DARK_GREY, GREEN, LAVENDER, RED};
use super::data::{self, Became, Place, Read};
use super::{asked::Reading, message, Fold, Held, HeldState, Key, Page, Spot};
use crate::fleet::list::closing::Closing;
use crate::fleet::list::levels::{Moved, Mover, Said, What};
use crate::fleet::list::{By, Question, Running, Source};

/// Under this many rows the questions beside the open one are one line, and the field has one rule.
pub const SMALL: usize = 20;
/// Under this many there is no blank row inside a question.
pub const LOW: usize = 30;
/// Under this many columns there is no room for more than a title.
pub const NARROW: usize = 60;
/// At the end of an answer's row, before its age or the way to change it.
const WAITS: &str = "waits for the assistant";
const CHANGE: &str = " · enter to change it";

/// Where a line belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Questions,
    Since,
    Asked,
    Rest,
    /// "What it decides", in place of the others.
    Decides,
}

/// A line of the page.
#[derive(Clone, Debug)]
pub struct Row {
    pub line: Line<'static>,
    pub spot: Option<Spot>,
    pub part: Part,
    /// Its group within that part, for `opt+↑`/`↓`.
    pub group: usize,
    /// Where the terminal's cursor goes in it.
    pub cursor: Option<usize>,
    /// The message whose end it is, when that is sorted.
    pub seen: Option<u64>,
    /// It only says what the rows under it are.
    pub heads: bool,
}

pub(super) fn bold() -> Style {
    Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
}

/// So many lines of a question that is too long for the window stand there at first.
const START: usize = 6;
/// The most rows of a question's title: the rest of a longer one is read on below.
const TITLE: usize = 4;
/// How many rows of a choice's label, and of its text, are shown where not all have room.
const FOLDED: usize = 2;

fn lit() -> Style {
    Style::new().fg(LAVENDER)
}

fn green() -> Style {
    Style::new().fg(GREEN)
}

fn width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.content.width()).sum()
}

/// `spans` in `room` columns, cut at the end.
fn fit(spans: Vec<Span<'static>>, room: usize) -> Vec<Span<'static>> {
    let mut left = room;
    let mut out = Vec::new();
    for s in spans {
        let w = s.content.width();
        if w > left {
            out.push(Span::styled(cut(&s.content, left), s.style));
            break;
        }
        left -= w;
        out.push(s);
    }
    out
}

/// `left`, cut where it has to be, and `right` at the end of the row.
pub fn ends(left: Vec<Span<'static>>, right: Vec<Span<'static>>, room: usize) -> Line<'static> {
    let need = width(&right);
    if need == 0 {
        return Line::from(fit(left, room));
    }
    let mut out = fit(left, room.saturating_sub(need + 2));
    let gap = room.saturating_sub(width(&out) + need);
    out.push(Span::raw(" ".repeat(gap)));
    out.extend(right);
    Line::from(fit(out, room))
}

/// Who ended a session's question, and why.
fn closed_by(c: &Closing) -> String {
    let what = match c.sure {
        true => "closed by the assistant, no longer needed",
        false => "the assistant tried to close it as no longer needed; nobody confirmed that",
    };
    format!("{what}: {}", plain(&c.why))
}

pub struct Builder<'a> {
    app: &'a App,
    page: &'a Page,
    read: &'a Read,
    /// The columns, the rows for the page's lines, and the window's.
    width: usize,
    room: usize,
    height: usize,
    /// Without empty rows, where all has no room else.
    tight: bool,
    now: Instant,
    /// The time by the server's clock.
    at: u64,
    part: Part,
    group: usize,
    out: Vec<Row>,
    /// The open prompt, once it is among them.
    prompt: Option<Drawn>,
}

impl<'a> Builder<'a> {
    pub fn new(
        app: &'a App,
        page: &'a Page,
        read: &'a Read,
        (width, room, height): (usize, usize, usize),
        now: Instant,
        at: u64,
    ) -> Builder<'a> {
        Builder {
            app,
            page,
            read,
            width,
            room,
            height,
            tight: false,
            now,
            at,
            part: Part::Questions,
            group: 0,
            out: Vec::new(),
            prompt: None,
        }
    }

    /// The lines, and the open prompt as it is in them.
    pub fn build(mut self) -> (Vec<Row>, Option<Drawn>) {
        if let Some(find) = &self.page.find {
            self.found_by(&find.text.trim().to_lowercase());
            return (self.out, None);
        }
        if let Some(b) = &self.page.behind {
            match b.ways {
                true => self.how_work_gets_done(),
                false => self.all_it_decides(),
            }
            return (self.out, None);
        }
        self.questions();
        self.changes();
        self.since();
        self.asked();
        self.rest();
        (self.out, self.prompt)
    }

    fn on(&self, spot: &Spot) -> bool {
        // With words in the field `enter` sends those: no row is what it acts on.
        self.page.at == *spot && !self.page.writes()
    }

    fn push(&mut self, line: impl Into<Line<'static>>, spot: Option<Spot>) {
        self.out.push(Row {
            line: line.into(),
            spot,
            part: self.part,
            group: self.group,
            cursor: None,
            seen: None,
            heads: false,
        });
    }

    /// A group begins with the next row: `opt+↑`/`↓` stop at the first place in it.
    fn begins(&mut self) {
        self.group += 1;
    }

    /// What the rows under it are.
    fn heading(&mut self, line: Line<'static>) {
        self.begins();
        self.push(line, None);
        self.out.last_mut().expect("just pushed").heads = true;
    }

    /// An empty row, but never two, nor one at the top.
    fn gap(&mut self) {
        if !self.tight && self.out.last().is_some_and(|r| r.line.width() > 0) {
            self.push(Line::default(), None);
        }
    }

    fn unfolded(&self, f: Fold) -> bool {
        self.page.unfolded.contains(&f)
    }

    /// `❯` in column `at` where the cursor is on `spot`, and blanks up to `to`.
    fn lead(&self, spot: &Spot, at: usize, to: usize) -> Span<'static> {
        match self.on(spot) {
            true => Span::styled(
                format!("{}❯{}", " ".repeat(at), " ".repeat(to - at - 1)),
                lit(),
            ),
            false => Span::raw(" ".repeat(to)),
        }
    }

    fn style(&self, spot: &Spot, other: Style) -> Style {
        match self.on(spot) {
            true => lit(),
            false => other,
        }
    }

    /// The row of a question or fold: the cursor's `❯` stands before its sign.
    fn sign(&self, spot: &Spot, sign: &'static str, style: Style) -> Vec<Span<'static>> {
        let lead = if self.on(spot) { "❯" } else { " " };
        vec![
            Span::styled(lead, lit()),
            Span::styled(sign, style),
            Span::raw(" "),
        ]
    }

    /// A session's name and an age, at the end of a row.
    fn who(&self, who: &str, at: Option<u64>) -> Vec<Span<'static>> {
        let who = match self.width < NARROW {
            true => String::new(),
            false => cut(who, 24),
        };
        let ago = match age(self.at, at) {
            s if s == "0s" => "now".into(),
            s => s,
        };
        vec![Span::styled(format!("{who}{ago:>6}"), grey())]
    }

    fn text(&mut self, text: &str, indent: usize, style: Style, spot: Option<Spot>) {
        for l in wrap(text, self.width.saturating_sub(indent + 1)) {
            let line = vec![Span::raw(" ".repeat(indent)), Span::styled(l, style)];
            self.push(line, spot.clone());
        }
    }

    // The questions.

    fn questions(&mut self) {
        let open = self.page.open_question().cloned();
        let folds = self.height < SMALL && open.is_some() && !self.unfolded(Fold::Others);
        let mut others = 0;
        for r in self.page.rows.clone() {
            if open.as_ref() == Some(&r.key) {
                self.question(&r);
            } else if folds && self.app.waits(&r.key) {
                others += 1;
            } else {
                self.closed(&r);
            }
        }
        if others > 0 {
            let of = if others == 1 { "" } else { "s" };
            self.fold(
                Fold::Others,
                &format!("{others} more question{of}"),
                None,
                "",
            );
        }
        let coming = self.read.whole.decisions.values();
        let coming = coming.filter(|d| d.waits(self.at)).count();
        if self.page.rows.is_empty() && self.page.changes.is_empty() && coming == 0 {
            let r = &self.read.whole.requests;
            let empty = !r.values().any(|r| r.closed_at.is_none());
            let text = match empty {
                true => "Nothing waits for you, and nothing is on the list.",
                false => "Nothing waits for you.",
            };
            self.push(Line::styled(format!("  {text}"), grey()), None);
            if empty {
                self.gap();
                let text = format!(
                    "Type below what you want for {}, one thing or ten: a wish, something that is \
                     broken, a half idea, a question. The assistant sorts them, and here you see how \
                     far each one is.",
                    self.read.title()
                );
                for l in wrap(&text, self.width.saturating_sub(4).min(90)) {
                    self.push(format!("  {l}"), None);
                }
            }
        }
    }

    fn closed(&mut self, r: &super::Row) {
        let spot = Spot::Question(r.key.clone());
        if self.app.waits(&r.key) {
            let mut left = self.sign(&spot, "?", Style::new().fg(AMBER));
            left.push(Span::styled(
                r.title.clone(),
                self.style(&spot, Style::new()),
            ));
            let line = ends(left, self.who(&r.who, r.at), self.width);
            return self.push(line, Some(spot));
        }
        let held = self.app.held(&r.key);
        let here = self.on(&spot);
        let n = match &r.key {
            Key::Asked(n) => *n,
            _ if held.is_none() => return self.over(r, &spot),
            _ => 0,
        };
        let q = self.read.whole.questions.get(&n);
        let answer = match (held, q) {
            (Some(Held { reply: Some(a), .. }), _) => Some(a.text.clone()),
            (Some(h), q) => match (h.picked, &h.words) {
                (Some(p), _) => q.and_then(|q| Some(q.options.get(p - 1)?.label.clone())),
                (_, w) => w.clone(),
            },
            (None, Some(q)) => self.read.whole.answered(q),
            (None, None) => return,
        };
        let right = |b: &Self| b.who(&r.who, r.at);
        let Some(answer) = answer.map(|a| plain(&a)) else {
            let why = plain(q.and_then(|q| q.settled.as_deref()).unwrap_or_default());
            let how = format!("no longer needed: {why}");
            let right = right(self);
            return self.ended(&spot, ("–", grey()), &r.title, (how, grey()), right, 0);
        };
        let given = q.and_then(|q| q.answer.as_ref());
        let pressed = given.is_some_and(|a| a.source == Source::Pressed);
        if held.is_none() && !pressed {
            // Not from a page like this one.
            let how = match q.is_some_and(|q| q.imported()) {
                true => format!("answered in the list before: {answer}"),
                false => format!("answered in its session: {answer}"),
            };
            let right = match q.filter(|q| q.unread()) {
                Some(q) => self.read_yet(q, here),
                None => right(self),
            };
            return self.ended(&spot, ("–", grey()), &r.title, (how, grey()), right, 0);
        }
        let right = match (held, q) {
            (Some(h), _) => self.on_its_way(h, &r.who, here, &r.key),
            (None, Some(q)) => self.read_yet(q, here),
            (None, None) => Vec::new(),
        };
        // As much as is said there at most, so that the row stays as it is once that is gone.
        let to = if r.who.is_empty() {
            "the assistant"
        } else {
            &r.who
        };
        let goes = format!("goes to {to} · ↑ enter to change it");
        let most = goes.width().max(WAITS.width() + CHANGE.width());
        let answer = (answer, Style::new());
        self.ended(&spot, ("✓", green()), &r.title, answer, right, most);
    }

    /// Whether the assistant has read the answer to `q`, for the end of its row.
    fn read_yet(&self, q: &Question, here: bool) -> Vec<Span<'static>> {
        if q.taken() {
            return vec![Span::styled("the assistant has read it", grey())];
        }
        let since = q.answer.as_ref().map_or(self.at, |a| a.at);
        let ago = match self.at.saturating_sub(since) {
            0..60_000 => String::new(),
            _ => format!(", {}", age(self.at, Some(since))),
        };
        // Without the age, so that it needs no more room than while the answer was held.
        let (long, short) = match here {
            true => (
                format!("{WAITS}{CHANGE}"),
                CHANGE.trim_start_matches(" · ").to_owned(),
            ),
            false => (format!("{WAITS}{ago}"), format!("not read{ago}")),
        };
        // The question is what the row is about.
        let fits = long.width() <= self.width / 2;
        vec![Span::styled(if fits { long } else { short }, grey())]
    }

    /// Where an answer to `key` is, for the end of its row.
    fn on_its_way(&self, h: &Held, who: &str, here: bool, key: &Key) -> Vec<Span<'static>> {
        let change = if here {
            "enter to change it"
        } else {
            "↑ enter to change it"
        };
        let to = if who.is_empty() { "the assistant" } else { who };
        match h.state {
            HeldState::Holding => {
                let goes = match h.for_good {
                    true => format!("goes in {}s", h.left(self.now)),
                    false => format!("goes to {to}"),
                };
                vec![Span::styled(format!("{goes} · {change}"), grey())]
            }
            HeldState::Waiting if h.tried.is_some() => {
                vec![Span::raw("not confirmed yet, tried again")]
            }
            HeldState::Waiting => vec![
                Span::raw(format!("waits for {}", self.away(key))),
                Span::styled(format!(" · {change}"), grey()),
            ],
            HeldState::Sending => vec![Span::styled("on its way", grey())],
            HeldState::Sent(_) => Vec::new(),
        }
    }

    /// What keeps an answer to question `key` from getting there.
    fn away(&self, key: &Key) -> String {
        let s = key.session().and_then(|id| data::session(self.app, id));
        match s.filter(|s| s.offline_since.is_some()) {
            Some(s) => plain(&s.machine),
            None if key.session().is_some() => "its session".into(),
            None => "the server".into(),
        }
    }

    /// The row of what a session waits for no longer, as far as that is known here.
    fn over(&mut self, r: &super::Row, spot: &Spot) {
        let right = self.who(&r.who, r.at);
        let pressed = match &r.key {
            Key::Prompt(_, id) => self.app.lists.prompts.get(id),
            _ => None,
        };
        if let Some(p) = pressed {
            let way = vec![Span::styled("on its way", grey())];
            let answer = (p.text.clone(), Style::new());
            return self.ended(spot, ("✓", green()), &r.title, answer, way, 0);
        }
        if let Some((own, how)) = self.page.told.get(&r.key).cloned() {
            let (sign, style) = match own {
                true => (("✓", green()), Style::new()),
                false => (("–", grey()), grey()),
            };
            return self.ended(spot, sign, &r.title, (how, style), right, 0);
        }
        if let Some(c) = self.read.closed_in(r) {
            let how = (closed_by(c), grey());
            return self.ended(spot, ("–", grey()), &r.title, how, right, 0);
        }
        let s = r.key.session().and_then(|id| data::session(self.app, id));
        let how = match s.filter(|s| s.offline_since.is_some()) {
            Some(s) => format!("{} is offline", plain(&s.machine)),
            // What became of it only its session knows.
            None => "no longer waits for you".into(),
        };
        self.ended(spot, ("–", grey()), &r.title, (how, grey()), right, 0);
    }

    /// The row of a question that waits no longer, with how it ended. Where `right`, or the `most`
    /// that stands there at another time, leaves too little room, that goes under it, all of it.
    fn ended(
        &mut self,
        spot: &Spot,
        (sign, colour): (&'static str, Style),
        title: &str,
        (how, style): (String, Style),
        right: Vec<Span<'static>>,
        most: usize,
    ) {
        let mut left = self.sign(spot, sign, colour);
        let beside = width(&right).max(most) + 2;
        let one = 3 + title.width() + 2 + how.width() + beside <= self.width;
        let room = self.width.saturating_sub(3 + width(&right) + 2);
        left.push(Span::styled(cut(title, room), self.style(spot, grey())));
        if one {
            left.push(Span::styled(format!("  {how}"), style));
        }
        self.push(ends(left, right, self.width), Some(spot.clone()));
        if !one {
            self.text(&how, 3, style, Some(spot.clone()));
        }
    }

    /// The open question: all it takes to answer it.
    fn question(&mut self, r: &super::Row) {
        let head = Spot::Question(r.key.clone());
        let right = self.who(&r.who, r.at);
        let asks = self.page.asks(&r.key).filter(|a| a.whole());
        let q = match &r.key {
            Key::Asked(n) => self.read.whole.questions.get(n).cloned(),
            _ => asks.map(|a| a.question()),
        };
        let (at, of) = asks.map_or((1, 1), |a| a.place());
        // The answers to a dialog's other questions stand over the open one: they go together.
        for (i, title, answer) in asks.map_or(Vec::new(), |a| a.answered()) {
            let spot = Spot::Step(r.key.clone(), i);
            let answer = (answer, Style::new());
            self.ended(&spot, ("✓", green()), &title, answer, Vec::new(), 0);
        }
        let name = match (&q, asks) {
            (Some(q), Some(_)) => &q.text,
            _ => &r.title,
        };
        let for_good = q.as_ref().is_some_and(|q| q.for_good);
        let place = match of {
            0 | 1 => String::new(),
            of => format!("   question {at} of {of}"),
        };
        let beside = 4 + place.width() + width(&right).max(6);
        let mut title = wrap(name, self.width.saturating_sub(beside));
        if title.is_empty() {
            title.push(String::new());
        }
        let rest = match q.is_some() && title.len() > TITLE {
            true => title.split_off(TITLE),
            false => Vec::new(),
        };
        let start = self.out.len();
        let last = title.len() - 1;
        for (i, t) in title.into_iter().enumerate() {
            let mut left = match i {
                0 => self.sign(&Spot::Nowhere, "?", Style::new().fg(AMBER)),
                _ => vec![Span::raw("   ")],
            };
            left.push(Span::styled(t, bold()));
            let right = if i == 0 { right.clone() } else { Vec::new() };
            let red = Span::styled("   can't be undone", Style::new().fg(RED));
            let fits = width(&left) + red.width() + 2 + width(&right) <= self.width;
            if for_good && i == last && fits {
                left.push(red.clone());
            }
            if !place.is_empty() && i == last {
                left.push(Span::styled(place.clone(), grey()));
            }
            self.push(ends(left, right, self.width), Some(head.clone()));
            if for_good && i == last && !fits {
                self.push(red, Some(head.clone()));
            }
        }
        match q {
            Some(q) => self.asked_by_list(&r.key, &q, start, rest),
            None => self.asked_by_session(&r.key, &head, start),
        }
        if self.height >= SMALL {
            self.gap();
        }
    }

    fn asked_by_session(&mut self, key: &Key, head: &Spot, start: usize) {
        let Some(s) = key.session().and_then(|id| data::session(self.app, id)) else {
            return;
        };
        let small = |b: &mut Self, text: &str, style| b.text(text, 3, style, Some(head.clone()));
        match key {
            Key::Prompt(_, id) => {
                let used = self.out.len() - start + usize::from(self.height >= SMALL);
                let size = (self.width.saturating_sub(4), self.room.saturating_sub(used));
                if let Some(d) = self.app.ask_draw(id, size, self.now, self.at) {
                    self.prompt(key, d);
                }
                return;
            }
            Key::Dialog(_, id) if self.app.dialog_here(key) => match self.page.reading.get(id) {
                _ if self.page.asks(key).is_some() => {}
                Some(Reading::Failed(why, _)) => {
                    let text = format!("What it asks could not be read: {}.", plain(why));
                    small(self, &text, Style::new().fg(AMBER));
                    return small(self, "Trying again…", grey());
                }
                _ => return small(self, "reading what it asks…", grey()),
            },
            _ => {}
        }
        let text = match super::super::model::needs_input(&s.info) {
            true => {
                "You can't pick this one here: → opens its session, pick there. ← brings you back."
            }
            false => "→ opens its session. ← brings you back.",
        };
        small(self, text, Style::new());
    }

    /// The open prompt, as `d` has it: its choices stand where a question's do.
    fn prompt(&mut self, key: &Key, d: Drawn) {
        let first = self.out.len();
        let choose = d.choose.unwrap_or(usize::MAX);
        for (i, (line, choice)) in d.lines.iter().zip(&d.choices).enumerate() {
            let spot = match choice {
                Some(super::Choice::Allow) => Spot::Choice(key.clone(), 1),
                Some(super::Choice::Deny) => Spot::Choice(key.clone(), 2),
                None => Spot::Question(key.clone()),
            };
            // Before a choice there is room for the cursor's sign.
            let indent = if i < choose { 3 } else { 1 };
            let spans = [vec![Span::raw(" ".repeat(indent))], line.spans.clone()].concat();
            let line = Line::from(spans).style(line.style);
            self.push(line, Some(spot));
        }
        if let Some((line, col)) = d.cursor {
            if let Some(row) = self.out.get_mut(first + line) {
                row.cursor = Some(col + 1);
            }
        }
        self.prompt = Some(d);
    }

    /// All of question `q`, but for its title; `rest` is what of that had no room.
    fn asked_by_list(&mut self, key: &Key, q: &Question, start: usize, rest: Vec<String>) {
        let head = Spot::Question(key.clone());
        let blank = self.height >= LOW;
        let all = self.page.all.contains(key);
        let rest = rest.into_iter().map(|l| vec![Span::styled(l, bold())]);
        let mut detail: Vec<Vec<Span<'static>>> = rest.collect();
        for l in q.detail.lines() {
            match l.trim().is_empty() {
                true => detail.push(Vec::new()),
                // A session's question is shown as it stands: that is what is answered.
                false if matches!(key, Key::Dialog(..)) => {
                    let l = l.replace(char::is_control, " ");
                    let rows = wrap(&l, self.width.saturating_sub(4));
                    detail.extend(rows.into_iter().map(|l| vec![Span::raw(l)]));
                }
                false => detail.extend(marked(l, self.width.saturating_sub(4))),
            }
        }

        let belongs = self.page.asks(key).and_then(|a| a.belongs());
        if let Some(b) = belongs.filter(|b| !b.said.is_empty()) {
            if !detail.is_empty() {
                detail.push(Vec::new());
            }
            let rows = message::rows(&b.said, self.width.saturating_sub(6));
            let rows = rows.into_iter();
            detail.extend(rows.map(|r| [vec![message::bar()], r].concat()));
        }

        // What comes after the detail, on lines of its own, to see how much of that there is room for.
        let before = std::mem::take(&mut self.out);
        if self.page.asks(key).is_some_and(|a| a.hides()) {
            let text = "Something in it looks like a password or key and is hidden: •••";
            self.text(text, 3, Style::new().fg(AMBER), Some(head.clone()));
            if blank {
                self.gap();
            }
        }
        self.leave(q, &head);
        self.seen_first(key, q);
        if q.run.is_some() && blank {
            self.gap();
        }
        if self.page.asks(key).is_some_and(|a| !a.takes()) {
            let text = "Its session takes no answer from here right now: → opens it.";
            self.text(text, 3, Style::new().fg(AMBER), Some(head.clone()));
        }
        let first = self.out.len();
        self.choices(key, q, all, usize::MAX);
        let mut folded = 0;
        let title = before.len() - start;
        if !all && title + usize::from(blank) + self.out.len() > self.room {
            let whole = self.out.split_off(first).len();
            self.choices(key, q, all, FOLDED);
            folded = whole + first - self.out.len();
        }
        let after = std::mem::replace(&mut self.out, before);

        let used = self.out.len() - start + usize::from(blank) + after.len();
        let left = self.room.saturating_sub(used).max(1);
        let long = detail.len() > left;
        let shown = match long && !all {
            true => left.saturating_sub(1).clamp(1, START),
            false => detail.len(),
        };
        // It doesn't stop at a blank row.
        let blank_row = |l: &Vec<Span>| l.iter().all(|s| matches!(s.content.trim(), "" | "│"));
        let ends = detail[..shown].iter().rposition(|l| !blank_row(l));
        let shown = match ends {
            Some(i) if long && !all => i + 1,
            _ => shown,
        };
        let more = detail.len() - shown + folded;
        for l in detail.into_iter().take(shown) {
            let line = [vec![Span::raw("   ")], l].concat();
            self.push(line, Some(head.clone()));
        }
        if more > 0 {
            let spot = Spot::All(key.clone());
            let label = match more {
                1 => "Show all of it, 1 more line".to_owned(),
                n => format!("Show all of it, {n} more lines"),
            };
            let line = vec![
                self.lead(&spot, 1, 3),
                Span::styled(format!("▸ {label}"), self.style(&spot, Style::new())),
            ];
            self.push(line, Some(spot));
        }
        if blank {
            self.gap();
        }
        self.out.extend(after);
    }

    /// What the yes to `q` lets the assistant do, beside what it asks.
    fn leave(&mut self, q: &Question, head: &Spot) {
        let areas: Vec<_> = q.areas.keys().map(|a| a.name()).collect();
        if let Some(n) = q.yes.filter(|_| !areas.is_empty()) {
            let text = format!("{n} counts as your yes for: {}", areas.join(", "));
            self.text(&text, 3, grey(), Some(head.clone()));
        }
    }

    /// The pictures, and what is to be copied.
    fn seen_first(&mut self, key: &Key, q: &Question) {
        let asks = self.page.asks(key);
        let (theirs, files) =
            asks.map_or_else(Default::default, |a| (a.files(true), a.files(false)));
        let pictures = q.pictures.len() + theirs.len();
        if pictures + files.len() > 0 {
            let spot = Spot::Pictures(key.clone());
            let captions = q.pictures.iter().map(|p| &p.caption);
            let its = theirs.iter().chain(&files).map(|f| &f.label);
            let names: Vec<_> = (captions.chain(its).map(|c| plain(c)))
                .filter(|c| !c.is_empty())
                .collect();
            let names = match names.is_empty() {
                true => String::new(),
                false => format!(": {}", names.join(", ")),
            };
            let label = match (pictures, files.len()) {
                (1, 0) => format!("▣ See the picture{names}"),
                (n, 0) => format!("▣ See {n} pictures{names}"),
                (0, 1) => format!("▣ See the file{names}"),
                (0, n) => format!("▣ See {n} files{names}"),
                (n, m) => {
                    let s = |n: usize| if n == 1 { "" } else { "s" };
                    format!("▣ See {n} picture{} and {m} file{}{names}", s(n), s(m))
                }
            };
            let mut line = vec![
                self.lead(&spot, 1, 3),
                Span::styled(label, self.style(&spot, Style::new())),
            ];
            if self.width > 80 {
                line.push(Span::styled("   in your browser", grey()));
            }
            self.push(Line::from(fit(line, self.width)), Some(spot));
        }
        if let Some(run) = &q.run {
            let spot = Spot::Copy(key.clone());
            let label = format!("⧉ Copy this, and run it in Terminal on {}", plain(&run.on));
            let mut line = vec![
                self.lead(&spot, 1, 3),
                Span::styled(label, self.style(&spot, Style::new())),
            ];
            if let Some((_, how)) = self.page.copied.as_ref().filter(|(k, _)| k == key) {
                line.push(Span::styled(format!("   {how}"), grey()));
            }
            self.push(Line::from(fit(line, self.width)), Some(spot.clone()));
            for l in run.text.lines() {
                // Every character of it: they are asked to run it.
                let chars: Vec<char> = l.chars().collect();
                for part in chars.chunks(self.width.saturating_sub(8).max(8)) {
                    let part: String = part.iter().collect();
                    self.push(format!("       {part}"), Some(spot.clone()));
                }
            }
        }
    }

    /// The choices, each with at most `most` rows of its label and of what is said about it.
    fn choices(&mut self, key: &Key, q: &Question, all: bool, most: usize) {
        let few = |mut rows: Vec<String>, room: usize| {
            if rows.len() > most {
                rows.truncate(most);
                let last = rows.last_mut().expect("some are left");
                *last = cut(&format!("{last} …"), room.max(2));
                if !last.ends_with('…') {
                    last.push('…');
                }
            }
            rows
        };
        let ticks = self.page.asks(key).and_then(|a| a.ticks().cloned());
        let boxed = if ticks.is_some() { 2 } else { 0 };
        for (i, o) in q.options.iter().enumerate() {
            let n = i + 1;
            let spot = Spot::Choice(key.clone(), n);
            let style = self.style(&spot, Style::new());
            let sign = match &ticks {
                None => "",
                Some(t) if t.contains(&n) => "☑ ",
                Some(_) => "☐ ",
            };
            let room = self.width.saturating_sub(6 + boxed);
            let label = few(wrap(&o.label, room), room);
            for (i, l) in label.iter().enumerate() {
                let lead = match i {
                    0 => {
                        let n = Span::styled(format!("{n} {sign}"), style);
                        vec![self.lead(&spot, 1, 3), n]
                    }
                    _ => vec![Span::raw(" ".repeat(5 + boxed))],
                };
                let mut line = [lead, vec![Span::styled(l.clone(), style)]].concat();
                if q.pick == Some(n) && i + 1 == label.len() {
                    let why = format!("✦ my pick: {}", plain(&q.why));
                    let fits = width(&line) + 2 + why.width() < self.width;
                    if self.width < NARROW && !all {
                        line.push(Span::styled("  ✦ my pick", green()));
                        self.push(line, Some(spot.clone()));
                        // In the smallest windows the choices come first.
                        if self.height >= SMALL {
                            self.text(&plain(&q.why), 7, green(), Some(spot.clone()));
                        }
                        continue;
                    } else if fits {
                        line.push(Span::styled(format!("  {why}"), green()));
                    } else {
                        self.push(line, Some(spot.clone()));
                        self.text(&why, 5, green(), Some(spot.clone()));
                        continue;
                    }
                }
                self.push(line, Some(spot.clone()));
            }
            let (indent, text) = (7 + boxed, plain(&o.text));
            if !text.is_empty() {
                let room = self.width.saturating_sub(indent);
                for l in few(wrap(&text, room), room) {
                    let line = vec![Span::raw(" ".repeat(indent)), Span::styled(l, grey())];
                    self.push(line, Some(spot.clone()));
                }
            }
        }
        let n = q.options.len() + 1;
        let spot = Spot::Choice(key.clone(), n);
        let style = self.style(&spot, Style::new());
        let lead = vec![
            self.lead(&spot, 1, 3),
            Span::styled(format!("{n} ✎ "), style),
        ];
        let typed = self.page.words.own.get(key);
        self.typed(lead, typed, "In my own words", style, spot);
    }

    /// A line to write on: what is typed there, or `hint`.
    fn typed(
        &mut self,
        lead: Vec<Span<'static>>,
        input: Option<&Input>,
        hint: &str,
        style: Style,
        spot: Spot,
    ) {
        let indent = width(&lead);
        let Some(input) = input.filter(|i| !i.is_empty()) else {
            let line = [lead, vec![Span::styled(hint.to_owned(), style)]].concat();
            let on = self.on(&spot);
            self.push(line, Some(spot));
            self.out.last_mut().expect("just pushed").cursor = on.then_some(indent);
            return;
        };
        let on = self.on(&spot);
        let chars: Vec<char> = input.text.chars().collect();
        let rows = input.rows(self.width.saturating_sub(indent + 1));
        let cursor = input.cursor.min(chars.len());
        let line = rows.iter().rposition(|(a, _)| *a <= cursor).unwrap_or(0);
        for (i, (a, b)) in rows.iter().enumerate() {
            let text: String = chars[*a..*b].iter().collect();
            let lead = match i {
                0 => lead.clone(),
                _ => vec![Span::raw(" ".repeat(indent))],
            };
            let text = Span::styled(text, if on { Style::new() } else { grey() });
            self.push([lead, vec![text]].concat(), Some(spot.clone()));
            if on && i == line {
                let row = self.out.last_mut().expect("just pushed");
                row.cursor = Some(indent + cursor - a);
            }
        }
    }

    // What came since they were here.

    fn since(&mut self) {
        self.part = Part::Since;
        let (opened, since) = (self.page.opened, self.page.since);
        // An answer that still stands among the questions says it there.
        let stands = |n: &u64| {
            let to = self.read.whole.messages[n].to.map(Key::Asked);
            to.is_some_and(|k| self.page.rows.iter().any(|r| r.key == k))
        };
        let told = data::told(self.read).filter(|n| !stands(n));
        let told: Vec<u64> = told.collect();
        let is_new = |n: &u64| self.read.whole.messages[n].at >= opened;
        let (new, old): (Vec<u64>, Vec<u64>) = told.into_iter().partition(is_new);
        let went: Vec<u64> = {
            let r = self.read.whole.requests.iter();
            let its = r.filter(|(_, r)| {
                r.parent.is_none() && !r.dropped && r.closed_at.is_some_and(|c| c > since)
            });
            let mut its: Vec<_> = its.map(|(n, r)| (r.closed_at, *n)).collect();
            its.sort();
            its.into_iter().map(|(_, n)| n).collect()
        };
        // One that stands among the questions says it there.
        let stands = |c: &Closing| {
            let mut rows = self.page.rows.iter();
            rows.any(|r| !self.app.waits(&r.key) && self.read.closed_in(r) == Some(c))
        };
        let closed = self.read.closed.iter().filter(|c| c.at > since);
        let closed: Vec<Closing> = closed.filter(|c| !stands(c)).cloned().collect();
        let decided = data::decided(self.read, since, None);
        // What they did on this page they know.
        let theirs = |m: &Moved| matches!(m.by, Mover::Owner | Mover::Yes | Mover::Undone);
        let moves = self.read.whole.about.moves.iter();
        let moves: Vec<_> = moves
            .filter(|m| m.at > since && !(m.at >= opened && theirs(m)))
            .collect();
        // Scripts and stages; a level says so itself.
        let agreed = self.read.whole.changes.iter().filter_map(|(n, c)| {
            let v = c.verdict.as_ref().filter(|v| v.said == Said::Yes)?;
            let its = matches!(c.what, What::Stages { .. } | What::Check { .. });
            let new = its && v.at > since && v.at < opened;
            new.then(|| (c, v.at, self.read.whole.holds(*n)))
        });
        let agreed: Vec<_> = agreed.collect();
        let some = !decided.is_empty() || !moves.is_empty() || !agreed.is_empty();
        if !old.is_empty() || !went.is_empty() || !closed.is_empty() || some {
            self.gap();
            let when = data::when(since, self.at, None);
            self.heading(Line::styled(format!("Since {when}"), bold()));
            for n in old {
                self.message(n);
            }
            if !went.is_empty() {
                let names = self.names(&went, self.width.saturating_sub(18));
                self.fold(Fold::WentOut, "went out", Some(went.len()), &names);
                if self.unfolded(Fold::WentOut) {
                    for n in went {
                        let r = &self.read.whole.requests[&n];
                        let note = r.note.as_deref().map(plain).unwrap_or_default();
                        let (title, at) = (plain(&r.title), data::since(r));
                        self.pair(&title, &note, at);
                    }
                }
            }
            for c in &closed {
                self.closing(c);
            }
            self.decided(&decided);
            for m in moves {
                self.moved(m);
            }
            for (c, at, holds) in agreed {
                self.agreed(c, at, holds);
            }
        }
        if !new.is_empty() || !self.page.words.said.is_empty() {
            self.gap();
            self.heading(Line::styled("Just now", bold()));
            for n in new {
                self.message(n);
            }
            for s in &self.page.words.said {
                self.words(&self.about(s.about), &s.text, None, 3);
                self.push(Line::styled("     ✻ on its way", grey()), None);
            }
        }
    }

    /// A session's question that the assistant closed: what it asked, and why it is over.
    fn closing(&mut self, c: &Closing) {
        let right = self.who(&self.read.short(&c.name), Some(c.at));
        let left = vec![
            Span::raw(" "),
            Span::styled("–", grey()),
            Span::styled(format!(" {}", plain(&c.asked)), Style::new()),
        ];
        self.push(ends(left, right, self.width), None);
        self.text(&closed_by(c), 3, grey(), None);
    }

    fn quoted(&self, text: &str, about: Option<u64>) -> String {
        let about = self.about(about);
        let room = self.width.saturating_sub(5 + about.width());
        format!("{about}“{}”", cut(&plain(text), room))
    }

    /// The request that words are about, to stand before them.
    fn about(&self, request: Option<u64>) -> String {
        let r = request.and_then(|r| self.read.whole.requests.get(&r));
        r.map_or(String::new(), |r| format!("{}: ", plain(&r.title)))
    }

    /// What the owner wrote, after what it is `about`, on `most` rows.
    fn words(&mut self, about: &str, text: &str, spot: Option<Spot>, most: usize) {
        let lines = wrap(
            &format!("{about}“{}”", plain(text)),
            self.width.saturating_sub(6),
        );
        let all = lines.len();
        let style = spot
            .as_ref()
            .map_or(Style::new(), |s| self.style(s, Style::new()));
        for (i, l) in lines.into_iter().take(most).enumerate() {
            let lead = match (&spot, i) {
                (Some(s), 0) => self.lead(s, 0, 3),
                _ => Span::raw("   "),
            };
            let mut line = vec![lead, Span::styled(l, style)];
            if i + 1 == most && all > most {
                line.push(Span::styled("… ▸", grey()));
            }
            self.push(line, spot.clone());
        }
    }

    /// Two rows for each thing that a message was: the words, and what became of them.
    fn message(&mut self, n: u64) {
        let spot = Spot::Message(n);
        let m = &self.read.whole.messages[&n];
        if m.sorted_at.is_none() {
            let most = match self.page.whole.contains(&n) {
                true => usize::MAX,
                false => 3,
            };
            let to = m.to.and_then(|q| self.read.whole.questions.get(&q));
            let about = match to {
                Some(q) => format!("{} ", plain(&q.text)),
                None => self.about(m.about),
            };
            self.words(&about, &m.text, Some(spot.clone()), most);
            let state = self.sorting();
            return self.push(Line::styled(format!("     {state}"), grey()), Some(spot));
        }
        let whole = self.page.whole.contains(&n);
        for (i, b) in data::became(self.read, n).into_iter().enumerate() {
            let lead = match i {
                0 => self.lead(&spot, 0, 3),
                _ => Span::raw("   "),
            };
            let (title, under) = match b {
                Became::Request(r) => {
                    let title = plain(&self.read.whole.requests[&r].title);
                    (title, vec![Span::styled(self.now_is(r), grey())])
                }
                Became::Said { quote, answer } => {
                    let quote = self.quoted(&quote, m.about.filter(|_| i == 0));
                    if whole {
                        let line = vec![lead, Span::styled(quote, self.style(&spot, Style::new()))];
                        self.push(line, Some(spot.clone()));
                        let white = Style::new().fg(Color::White);
                        self.text(&answer, 5, white, Some(spot.clone()));
                        continue;
                    }
                    let room = self.width.saturating_sub(5);
                    let one = plain(&answer);
                    let text = match one.width() > room {
                        true => format!("{} ▸", cut(&one, room.saturating_sub(2))),
                        false => one,
                    };
                    (
                        quote,
                        vec![Span::styled(text, Style::new().fg(Color::White))],
                    )
                }
            };
            let line = vec![lead, Span::styled(title, self.style(&spot, Style::new()))];
            self.push(Line::from(fit(line, self.width)), Some(spot.clone()));
            let under = [vec![Span::raw("     ")], under].concat();
            self.push(Line::from(fit(under, self.width)), Some(spot.clone()));
        }
        if let Some(r) = self.out.last_mut() {
            r.seen = Some(n);
        }
    }

    /// What becomes of words that the assistant hasn't sorted: never more than is so.
    fn sorting(&self) -> String {
        match self.read.whole.about.running {
            Running::Paused => return "kept until the assistant goes on".into(),
            Running::Off => return "kept: the assistant is turned off".into(),
            Running::SettingUp | Running::On => {}
        }
        match data::assistant(self.app, self.read) {
            None => "kept until the assistant is there".into(),
            Some(s) if s.offline_since.is_some() => format!("waits for {}", plain(&s.machine)),
            Some(s) if work_group(&s.info) == Work::Working => "✻ being sorted".into(),
            Some(_) => "kept: the assistant sorts it when it next looks at the list".into(),
        }
    }

    /// How a request that came out of a message is, in a line.
    fn now_is(&self, n: u64) -> String {
        let place = data::place(self.app, self.read, n, self.at);
        let line = data::line(self.app, self.read, n, &place);
        let with = |what: &str| match line.is_empty() {
            true => what.to_owned(),
            false => format!("{what}: {line}"),
        };
        match place {
            Place::NotStarted | Place::Found => with("not started"),
            Place::Waits => "waits for your answer".into(),
            Place::Done if self.read.whole.requests[&n].dropped => line,
            Place::Done => with("done"),
            _ if line.is_empty() || line == "started" => "a session started".into(),
            _ => line,
        }
    }

    // What they asked for.

    /// The names of `all`, as many as fit in `room`.
    fn names(&self, all: &[u64], room: usize) -> String {
        let of = |n: &u64| plain(&self.read.whole.requests[n].title);
        let mut out = String::new();
        for (i, name) in all.iter().map(of).enumerate() {
            let next = if i == 0 { name } else { format!(", {name}") };
            // Never cut in a name, but for the first.
            if i > 0 && out.width() + next.width() + 3 > room {
                return out + ", …";
            }
            out += &next;
        }
        out
    }

    fn fold(&mut self, f: Fold, name: &str, count: Option<usize>, more: &str) {
        self.begins();
        let spot = Spot::Fold(f);
        let open = self.unfolded(f);
        let mut line = self.sign(&spot, if open { "▾" } else { "▸" }, grey());
        let count = count.map_or(String::new(), |n| format!("  {n}"));
        line.push(Span::styled(
            format!("{name}{count}"),
            self.style(&spot, grey()),
        ));
        if !open && !more.is_empty() {
            line.push(Span::styled(format!("   {more}"), grey()));
        }
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    /// A row that nothing opens: what it is, and what is said of it.
    fn pair(&mut self, title: &str, text: &str, at: u64) {
        let col = self.column();
        let room = col.saturating_sub(5);
        let title = cut(title, room);
        let fill = " ".repeat(col.saturating_sub(3 + title.width()));
        let left = vec![
            Span::raw(format!("   {title}{fill}")),
            Span::styled(text.to_owned(), grey()),
        ];
        let line = ends(left, self.who("", Some(at)), self.width);
        self.push(line, None);
    }

    /// The column where a request's row says what happens with it.
    fn column(&self) -> usize {
        let titles = self.read.whole.requests.values();
        let titles = titles.filter(|r| r.parent.is_none() && r.closed_at.is_none());
        let longest = titles.map(|r| r.title.width() + 5).max().unwrap_or(0);
        (self.width * 5 / 13).max(longest).min(self.width / 2)
    }

    /// The requests that are no part of another, each with its place: as it was when the cursor came
    /// among them.
    fn places(&self) -> Vec<(u64, Place)> {
        let l = &self.read.whole;
        let top = l.requests.iter().filter(|(_, r)| r.parent.is_none());
        let mut now: Vec<(u64, Place)> = top
            .map(|(n, _)| (*n, data::place(self.app, self.read, *n, self.at)))
            .collect();
        let by_age = |(n, _): &(u64, Place)| (l.requests[n].asked_at, *n);
        now.sort_by_key(by_age);
        let among = match &self.page.at {
            Spot::Request(_)
            | Spot::Tell(_)
            | Spot::On(..)
            | Spot::Link(..)
            | Spot::Drop(_)
            | Spot::DropYes(_)
            | Spot::DropNo(_) => true,
            Spot::Fold(f) => {
                matches!(f, Fold::Waits | Fold::NotStarted | Fold::Done | Fold::Found)
            }
            _ => false,
        };
        let mut pinned = self.page.pinned.borrow_mut();
        if !among {
            *pinned = None;
            return now;
        }
        let was = pinned.get_or_insert_with(|| now.clone());
        was.retain(|(n, _)| l.requests.contains_key(n));
        let new: Vec<_> = (now.into_iter())
            .filter(|(n, _)| !was.iter().any(|(w, _)| w == n))
            .collect();
        was.extend(new);
        was.clone()
    }

    /// How many of theirs are open.
    pub fn open_requests(read: &Read) -> usize {
        let r = read.whole.requests.values();
        r.filter(|r| r.parent.is_none() && r.closed_at.is_none() && r.own.is_none())
            .count()
    }

    fn asked(&mut self) {
        self.part = Part::Asked;
        let places = self.places();
        let at = |p: &Place| -> Vec<u64> {
            let its = places.iter().filter(|(_, x)| x == p);
            its.map(|(n, _)| *n).collect()
        };
        let open = |(_, p): &&(u64, Place)| !matches!(p, Place::Done | Place::Found);
        let any = places.iter().any(|p| open(&p));
        let mut done = at(&Place::Done);
        done.sort_by_key(|n| std::cmp::Reverse(self.read.whole.requests[n].closed_at));
        if any {
            self.gap();
            self.heading(Line::styled("What you asked for", bold()));
        }
        self.stage("stands still", Style::new(), &at(&Place::Still));
        self.stage("in work", grey(), &at(&Place::InWork));
        for s in &self.read.whole.about.stages {
            self.stage(&plain(&s.name), grey(), &at(&Place::Stage(s.name.clone())));
        }
        self.stage(
            "everything passed, about to be closed",
            grey(),
            &at(&Place::Closing),
        );
        let waits = at(&Place::Waits);
        if !waits.is_empty() {
            let names = self.names(&waits, self.width.saturating_sub(31));
            self.fold(
                Fold::Waits,
                "waits for your answer",
                Some(waits.len()),
                &names,
            );
            if self.unfolded(Fold::Waits) {
                self.requests(&waits);
            }
        }
        let later = at(&Place::NotStarted);
        if !later.is_empty() {
            let next = format!("next: {}", self.names(&later[..1], self.width));
            self.fold(Fold::NotStarted, "not started", Some(later.len()), &next);
            if self.unfolded(Fold::NotStarted) {
                self.requests(&later);
            }
        }
        if done.is_empty() {
            return;
        }
        let latest = format!(
            "latest: {}",
            self.names(&done[..done.len().min(2)], self.width.saturating_sub(23))
        );
        if any && self.page.quiet {
            self.gap();
            self.heading(Line::styled("Done", bold()));
            let (last, before) = done.split_at(done.len().min(2));
            self.requests(last);
            if !before.is_empty() {
                self.fold(Fold::Done, "done before", Some(before.len()), "");
                if self.unfolded(Fold::Done) {
                    self.requests(before);
                }
            }
            return;
        }
        if any {
            self.fold(Fold::Done, "done", Some(done.len()), &latest);
        } else {
            self.gap();
            self.fold(Fold::Done, "Done", Some(done.len()), &latest);
        }
        if self.unfolded(Fold::Done) {
            self.requests(&done);
        }
    }

    fn stage(&mut self, name: &str, style: Style, its: &[u64]) {
        if its.is_empty() {
            return;
        }
        let line = Line::styled(format!(" {name}  {}", its.len()), style);
        self.heading(line);
        self.requests(its);
    }

    fn requests(&mut self, its: &[u64]) {
        for n in its {
            match &self.page.open {
                Some(super::Open::Request(o)) if o == n => self.opened(*n),
                _ => self.request(*n),
            }
        }
    }

    fn request(&mut self, n: u64) {
        let spot = Spot::Request(n);
        let r = &self.read.whole.requests[&n];
        let place = data::place(self.app, self.read, n, self.at);
        let col = self.column();
        let mut title = plain(&r.title);
        let mut line = Vec::new();
        if self.width >= NARROW {
            title = cut(&title, col.saturating_sub(5));
            let fill = " ".repeat(col.saturating_sub(3 + title.width()));
            let style = match place {
                Place::Still => Style::new().fg(Color::White),
                _ => grey(),
            };
            let said = data::line(self.app, self.read, n, &place);
            line = vec![Span::raw(fill), Span::styled(said, style)];
        }
        let title = Span::styled(title, self.style(&spot, Style::new()));
        let left = [vec![self.lead(&spot, 0, 3), title], line].concat();
        let right = self.who("", Some(data::since(r)));
        self.push(ends(left, right, self.width), Some(spot.clone()));
        if self.width < NARROW && place == Place::Still {
            // What happens next, which is what they look for here.
            let said = data::line(self.app, self.read, n, &place);
            self.text(&said, 5, Style::new().fg(Color::White), Some(spot));
        }
    }

    /// The open request: their words, how far it is, who is on it, and what can be done.
    fn opened(&mut self, n: u64) {
        let head = Spot::Request(n);
        let l = &self.read.whole;
        let r = &l.requests[&n];
        let mut left = self.sign(&head, "▾", Style::new());
        left.push(Span::styled(plain(&r.title), bold()));
        let right = self.who("", Some(data::since(r)));
        self.push(ends(left, right, self.width), Some(head.clone()));
        let words = match &r.own {
            None => {
                let from = r.from.and_then(|m| l.messages.get(&m));
                let who = match from.map(|m| m.source) {
                    Some(Source::Imported) => "You, in the list before",
                    _ => "You",
                };
                format!("{who}: “{}”", r.words.trim())
            }
            Some(why) => format!("The assistant found it: {}", why.trim()),
        };
        self.text(&words, 5, Style::new(), Some(head.clone()));
        self.passed(n, &head);
        self.parts(n, &head);
        if !r.line.is_empty() {
            let ago = age(self.at, r.line_at);
            let indent = 5 + ago.width() + 2;
            let line = wrap(&plain(&r.line), self.width.saturating_sub(indent + 1));
            for (i, l) in line.into_iter().enumerate() {
                let ago = if i == 0 { ago.as_str() } else { "" };
                let text = format!("{}{l}", " ".repeat(indent - 5 - ago.width()));
                let text = format!("     {ago}{text}");
                self.push(Line::styled(text, grey()), Some(head.clone()));
            }
        }
        if let Some(next) = r.next.as_ref().filter(|_| r.closed_at.is_none()) {
            let when = match next.look > self.at {
                true => format!(
                    " · looked at again in {} at the latest",
                    age(next.look, Some(self.at))
                ),
                false => String::new(),
            };
            let text = format!("Next: {}{when}", plain(&next.what));
            self.text(&text, 5, grey(), Some(head.clone()));
        }
        for (_, q) in l.asked_about(n) {
            if let Some(a) = l.answered(q) {
                let at = q.answer.as_ref().map_or(0, |a| a.at);
                let day = data::day(at, self.at, None);
                let who = match q.imported() {
                    true => "the list before says you",
                    false => "you",
                };
                let text = format!("{} → {}: {who}, {day}", plain(&q.text), plain(&a));
                self.text(&text, 5, grey(), Some(head.clone()));
            }
        }
        if let Some(note) = &r.note {
            let what = if r.dropped { "Dropped" } else { "Done" };
            self.text(
                &format!("{what}: {}", plain(note)),
                5,
                grey(),
                Some(head.clone()),
            );
        }
        let other = r.different.as_deref().map(plain);
        if let Some(d) = other.filter(|d| !d.eq_ignore_ascii_case("nothing")) {
            self.text(
                &format!("Other than you said: {d}"),
                5,
                Style::new(),
                Some(head),
            );
        }
        if self.height >= LOW {
            self.gap();
        }
        self.deeds(n);
        if self.height >= SMALL {
            self.gap();
        }
    }

    /// The stages: what passed and by whom, where it stands, what is left.
    fn passed(&mut self, n: u64, head: &Spot) {
        let l = &self.read.whole;
        let r = &l.requests[&n];
        let at = l.stage(n).map(|s| s.name.clone());
        let stages = l.stages_of(n);
        let here = at
            .as_ref()
            .and_then(|a| stages.iter().position(|s| s.name == *a));
        let mut all: Vec<Vec<Span<'static>>> = Vec::new();
        let mut word_only = false;
        for (i, s) in stages.iter().enumerate() {
            let name = plain(&s.name);
            all.push(match r.passed.get(&s.name) {
                Some(p) if Some(i) != here => {
                    let sure = p.by >= By::Check;
                    word_only |= !sure;
                    let sign = match sure {
                        true => Span::styled("✓ ", green()),
                        false => Span::raw("◐ "),
                    };
                    let yes = match p.by {
                        By::Owner => format!(", your yes {}", on_day(p.at, self.at)),
                        _ => String::new(),
                    };
                    vec![sign, Span::raw(format!("{name}{yes}"))]
                }
                _ if Some(i) == here => {
                    let parts = l.parts(n);
                    let done = parts.iter().filter(|p| p.closed_at.is_some()).count();
                    let of = match parts.len() {
                        0 => String::new(),
                        all => format!(", {done} of {all}"),
                    };
                    vec![Span::styled(format!("{name}{of}"), bold())]
                }
                // It went past this one, and nobody says that it passed.
                _ if here.is_none_or(|h| i < h) => vec![Span::styled(name, grey())],
                _ => vec![Span::styled(format!("○ {name}"), grey())],
            });
        }
        if word_only {
            all.push(vec![Span::styled("◐ a session's word only", grey())]);
        }
        let mut line: Vec<Span<'static>> = vec![Span::raw("     ")];
        for s in all {
            let first = width(&line) == 5;
            if !first && width(&line) + 3 + width(&s) > self.width {
                let full = std::mem::replace(&mut line, vec![Span::raw("     ")]);
                self.push(full, Some(head.clone()));
            } else if !first {
                line.push(Span::raw("   "));
            }
            line.extend(s);
        }
        if width(&line) > 5 {
            self.push(line, Some(head.clone()));
        }
    }

    fn parts(&mut self, n: u64, head: &Spot) {
        let parts = self.read.whole.parts(n);
        let (done, left): (Vec<_>, Vec<_>) = parts.iter().partition(|p| p.closed_at.is_some());
        // Whether pooltime or the owner looked, or a session only said so.
        let sure = |r: &crate::fleet::list::Request| match r
            .passed
            .values()
            .map(|p| p.by >= By::Check)
            .reduce(|a, b| a && b)
        {
            None => "",
            Some(true) => " ✓",
            Some(false) => " ◐ its word only",
        };
        let names = |all: &[&&crate::fleet::list::Request]| {
            let one = |p: &&&crate::fleet::list::Request| {
                let mark = if p.closed_at.is_some() { sure(p) } else { "" };
                format!("{}{mark}", plain(&p.title))
            };
            all.iter().map(one).collect::<Vec<_>>().join(", ")
        };
        let mut text = Vec::new();
        if !done.is_empty() {
            text.push(format!("Done: {}.", names(&done)));
        }
        if !left.is_empty() {
            text.push(format!("Left: {}.", names(&left)));
        }
        if !text.is_empty() {
            self.text(&text.join(" "), 5, grey(), Some(head.clone()));
        }
    }

    /// What can be done about an open request.
    fn deeds(&mut self, n: u64) {
        let r = &self.read.whole.requests[&n];
        let spot = Spot::Tell(n);
        let style = self.style(&spot, Style::new());
        let lead = vec![self.lead(&spot, 3, 5), Span::styled("✎ ", style)];
        let typed = self.page.words.tell.get(&n);
        self.typed(
            lead,
            typed,
            "Tell the assistant something about this",
            style,
            spot,
        );
        for w in &r.who {
            let Some(s) = data::session(self.app, &w.id) else {
                continue;
            };
            let spot = Spot::On(n, s.info.session_id.clone());
            let label = format!("→ The session on it: {}", self.read.short(&s.info.name));
            let said = plain(&summary(s));
            self.deed(spot, label, &said);
        }
        for (i, link) in r.links.iter().enumerate() {
            let label = match link_of(link) {
                Some((kind, number)) => format!("▣ {kind} #{number}"),
                None => format!("▣ {}", plain(link)),
            };
            self.deed(Spot::Link(n, i), label, "in your browser");
        }
        if r.closed_at.is_some() {
            return;
        }
        let what = self.touched(n);
        if self.page.dropping != Some(n) {
            let says = match what.is_empty() {
                true => String::new(),
                false => format!("says first what happens to {what}"),
            };
            return self.deed(Spot::Drop(n), "Drop it…".into(), &says);
        }
        let parts = self.read.whole.parts(n);
        let open = parts.iter().filter(|p| p.closed_at.is_none()).count();
        let with = match open {
            0 => String::new(),
            1 => ", with its open part".into(),
            n => format!(", with its {n} open parts"),
        };
        let rest = match what.is_empty() {
            true => String::new(),
            false => format!(
                " Nothing happens to {what} yet: the assistant is told, and clears that away."
            ),
        };
        let text = format!("Drop it? It goes off the list{with}, and can't be put back.{rest}");
        // A click on it is none: it stands where `Drop it…` was.
        self.text(&text, 5, Style::new(), None);
        self.deed(Spot::DropYes(n), "1 Drop it".into(), "");
        self.deed(Spot::DropNo(n), "2 Keep it".into(), "");
    }

    /// The sessions and pull requests of a request, in words.
    fn touched(&self, n: u64) -> String {
        let r = &self.read.whole.requests[&n];
        let there = r
            .who
            .iter()
            .filter(|w| data::session(self.app, &w.id).is_some());
        let sessions = there.count();
        let mut what: Vec<String> = match sessions {
            0 => Vec::new(),
            1 => vec!["the session".into()],
            n => vec![format!("the {n} sessions")],
        };
        let links = r.links.iter().filter_map(|l| link_of(l));
        let pulls = links.filter(|(kind, _)| *kind == "Pull request");
        what.extend(pulls.map(|(_, number)| format!("#{number}")));
        what.join(" and ")
    }

    fn deed(&mut self, spot: Spot, label: String, more: &str) {
        self.deed_at(spot, label, more, 5);
    }

    fn deed_at(&mut self, spot: Spot, label: String, more: &str, indent: usize) {
        let mut line = vec![
            self.lead(&spot, indent - 2, indent),
            Span::styled(label, self.style(&spot, Style::new())),
        ];
        if !more.is_empty() {
            line.push(Span::styled(format!("   {more}"), grey()));
        }
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    // The rest.

    fn rest(&mut self) {
        let places = self.places();
        self.part = Part::Rest;
        self.gap();
        let found = places.iter().filter(|(_, p)| *p == Place::Found);
        let found: Vec<u64> = found.map(|(n, _)| *n).collect();
        if !found.is_empty() {
            let more = "what the assistant came across by itself";
            self.fold(Fold::Found, "Found, not started", Some(found.len()), more);
            if self.unfolded(Fold::Found) {
                self.requests(&found);
            }
        }
        let picks = match data::picks(self.read) {
            (_, 0) => String::new(),
            (same, all) => format!(" · its pick was yours {same} of {all} times"),
        };
        if self.read.offered.is_empty() {
            // The server is from before there were levels.
            let line = format!("   What it decides   nothing by itself yet{picks}");
            let line = Line::from(fit(vec![Span::styled(line, grey())], self.width));
            self.push(line, None);
        } else {
            self.leads_there(&picks);
        }
        self.leads_to_ways();
        self.sessions();
        self.turns();
    }

    /// The way to pause it or turn it off.
    fn turns(&mut self) {
        let Some(h) = self.app.turns(&self.page.list) else {
            return;
        };
        let says = match h.running {
            Running::Paused => "Resume or turn off",
            _ => "Pause or turn off",
        };
        self.begins();
        let spot = Spot::Turn;
        let mut line = self.sign(&spot, "▸", grey());
        line.push(Span::styled(says, self.style(&spot, grey())));
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    fn sessions(&mut self) {
        let sessions = data::sessions(self.app, self.read);
        if sessions.is_empty() {
            return;
        }
        let busy = |s: &&&crate::fleet::proto::FleetSession| {
            s.offline_since.is_none() && work_group(&s.info) == Work::Working
        };
        let busy = sessions.iter().filter(busy).count();
        self.fold(
            Fold::Sessions,
            "Sessions",
            Some(sessions.len()),
            &format!("{busy} at work"),
        );
        if !self.unfolded(Fold::Sessions) {
            return;
        }
        let col = self.column();
        for s in sessions {
            let spot = Spot::Session(s.info.session_id.clone());
            let name = cut(&self.read.short(&s.info.name), col.saturating_sub(5));
            let fill = " ".repeat(col.saturating_sub(3 + name.width()));
            let left = vec![
                self.lead(&spot, 0, 3),
                Span::styled(name, self.style(&spot, Style::new())),
                Span::styled(format!("{fill}{}", plain(&summary(s))), grey()),
            ];
            let line = ends(left, self.who("", row_age(&s.info)), self.width);
            self.push(line, Some(spot));
        }
    }

    // What ctrl+f finds, also in what is done and answered.

    fn found_by(&mut self, text: &str) {
        if text.is_empty() {
            let hint = "Finds in everything on the list, also what is done and answered.";
            return self.push(Line::styled(format!("  {hint}"), grey()), None);
        }
        let l = &self.read.whole;
        let has = |all: &[&str]| all.iter().any(|t| t.to_lowercase().contains(text));
        for r in self.page.rows.clone() {
            let q = match &r.key {
                Key::Asked(n) => l.questions.get(n),
                _ => None,
            };
            if has(&[&r.title, &r.who, q.map_or("", |q| &q.detail)]) {
                self.closed(&r);
            }
        }
        self.part = Part::Asked;
        let mut its: Vec<_> = (l.requests.iter())
            .filter(|(_, r)| {
                let (note, line) = (r.note.as_deref().unwrap_or(""), r.line.as_str());
                has(&[&r.title, &r.words, line, note])
            })
            .collect();
        its.sort_by_key(|(n, r)| (r.closed_at.is_some(), std::cmp::Reverse(**n)));
        for (n, _) in its {
            self.request(*n);
        }
        self.part = Part::Since;
        for (n, q) in l.questions.iter().rev() {
            let shown = self.page.rows.iter().any(|r| r.key == Key::Asked(*n));
            let Some(answer) = l.answered(q).filter(|_| !shown) else {
                continue;
            };
            if has(&[&q.text, &q.detail, &answer]) {
                let at = q.answer.as_ref().map(|a| a.at);
                let left = vec![
                    Span::styled(" ✓", green()),
                    Span::styled(format!(" {}", plain(&q.text)), grey()),
                    Span::raw(format!("  {}", plain(&answer))),
                ];
                let line = ends(left, self.who("", at), self.width);
                self.push(line, None);
            }
        }
        for (n, m) in l.messages.iter().rev() {
            let answers: Vec<&str> = m.left_out.iter().map(|o| o.why.as_str()).collect();
            let own = m.source == Source::Pressed && m.session.is_none() && m.to.is_none();
            if own && (has(&[&m.text]) || has(&answers)) {
                self.message(*n);
            }
        }
        if self.out.is_empty() {
            self.push(
                Line::styled("  Nothing on the list has that.", grey()),
                None,
            );
        }
    }
}

/// `on Monday`, `yesterday` or `today`.
fn on_day(at: u64, now: u64) -> String {
    match data::day(at, now, None).as_str() {
        d @ ("today" | "yesterday") => d.to_owned(),
        d => format!("on {d}"),
    }
}

/// What a GitHub link is, and its number.
fn link_of(link: &str) -> Option<(&'static str, &str)> {
    let rest = link.strip_prefix("https://github.com/")?;
    let mut parts = rest.split(['/', '#', '?']).skip(2);
    let kind = match parts.next()? {
        "pull" => "Pull request",
        "issues" => "Issue",
        _ => return None,
    };
    let number = parts.next()?;
    let fine = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    fine.then_some((kind, number))
}

/// A line of Markdown in rows `room` wide: `code` and **strong** words bold, without their marks.
fn marked(line: &str, room: usize) -> Vec<Vec<Span<'static>>> {
    let line = line.replace(char::is_control, " ").replace("**", "`");
    let strong = line.trim_start().starts_with('#');
    let line = line.trim_start_matches(['#', ' ']).to_owned();
    let line = if strong { format!("`{line}`") } else { line };
    let rows = super::super::ui::wrap_code(&line, room);
    rows.into_iter().map(|l| l.spans).collect()
}

/// The top row: the project, what waits, and what is in work.
pub fn head(app: &App, page: &Page, width: usize, at: u64) -> Line<'static> {
    let Some(read) = &page.read else {
        return Line::styled("assistant", grey());
    };
    let title = read.title();
    let name = match title.to_lowercase().contains("assistant") {
        true => vec![Span::styled(title, bold())],
        false => vec![
            Span::styled(title, bold()),
            Span::styled(" assistant", grey()),
        ],
    };
    if let Some(b) = &page.behind {
        let what = match b.ways {
            true => "",
            false => "decided without you in 30 days",
        };
        return ends(name, vec![Span::styled(what, grey())], width);
    }
    let waits = page.rows.iter().filter(|r| app.waits(&r.key)).count();
    let requests = read
        .whole
        .requests
        .iter()
        .filter(|(_, r)| r.parent.is_none());
    let work = requests
        .filter(|(n, _)| data::place(app, read, **n, at).in_work())
        .count();
    let mut right = Vec::new();
    if waits > 0 {
        let amber = Style::new().fg(AMBER);
        right.push(Span::styled(format!("{waits} to answer"), amber));
    }
    let changes = page.changes.iter().filter(|n| app.waits(&Key::Change(**n)));
    match changes.count() {
        0 => {}
        n => {
            let dot = if right.is_empty() { "" } else { " · " };
            let of = if n == 1 { "" } else { "s" };
            let amber = Style::new().fg(AMBER);
            right.push(Span::styled(format!("{dot}{n} change{of}"), amber));
        }
    }
    // Wherever the page is scrolled to: it is done unless they say no.
    let coming = read.whole.decisions.values().filter(|d| d.waits(at));
    let coming = coming.count();
    if coming > 0 {
        let dot = if right.is_empty() { "" } else { " · " };
        let text = format!("{dot}{coming} can't be undone");
        right.push(Span::styled(text, Style::new().fg(AMBER)));
    }
    if work > 0 && width >= NARROW {
        let dot = if right.is_empty() { "" } else { " · " };
        right.push(Span::styled(format!("{dot}{work} in work"), grey()));
    }
    ends(name, right, width)
}

/// The row under it: trouble with the assistant itself, and what the owner can do meanwhile.
pub fn trouble(app: &App, page: &Page, width: usize) -> Line<'static> {
    let amber = Style::new().fg(AMBER);
    let line = |what: String, then: &str| {
        let then = Span::styled(format!(" {then}"), grey());
        Line::from(fit(vec![Span::styled(what, amber), then], width))
    };
    if !app.connected {
        return line(
            "The fleet server doesn't answer.".into(),
            "What you see is from before. What you send waits.",
        );
    }
    let Some(read) = &page.read else {
        return Line::default();
    };
    if let Some(why) = &page.trouble {
        return line(why.clone(), "What you see is from before.");
    }
    match read.whole.about.running {
        Running::Paused => {
            let waits = read.setup.as_ref().and_then(super::setup::How::waits);
            let what = match waits {
                Some(why) => format!(
                    "The assistant is paused, but not stopped yet: {}.",
                    plain(why)
                ),
                None => "The assistant is paused.".into(),
            };
            return line(what, "What you type waits.");
        }
        Running::Off => return line("The assistant is off.".into(), "What you type waits."),
        Running::SettingUp | Running::On => {}
    }
    if let Some(why) = read.setup.as_ref().and_then(super::setup::How::waits) {
        let what = format!("The assistant hasn't started yet: {}.", plain(why));
        return line(what, "You can answer. What you type waits.");
    }
    let Some(s) = data::assistant(app, read) else {
        return line(
            "The assistant's session is gone.".into(),
            "You can answer. What you type waits.",
        );
    };
    if s.offline_since.is_some() {
        let what = format!("{} is offline.", plain(&s.machine));
        return line(what, "You can answer. What you type waits.");
    }
    if let Some(super::super::pool::Runway::Out { until }) = app.pool.as_ref().map(|p| &p.runway) {
        let until = until
            .as_ref()
            .map_or(String::new(), |u| format!(" until {u}"));
        let what = format!("Your Claude plans are used up{until}.");
        let then = " The assistant goes on then. You can answer and type now.";
        let spans = vec![
            Span::styled(what, Style::new().fg(Color::White)),
            Span::styled(then, grey()),
        ];
        return Line::from(fit(spans, width));
    }
    Line::default()
}

/// A rule over the whole width, with what is further down at its end.
pub fn rule(width: usize, below: &str) -> Line<'static> {
    let dark = Style::new().fg(DARK_GREY);
    // The first of it says the most.
    let first = below.split(", ").next().unwrap_or_default();
    let below = match below.width() + 8 > width {
        true => first,
        false => below,
    };
    if below.is_empty() || below.width() + 8 > width {
        return Line::styled("─".repeat(width), dark);
    }
    let end = format!(" ↓ {below} ");
    let fill = width - end.width() - 2;
    Line::from(vec![
        Span::styled("─".repeat(fill), dark),
        Span::styled(end, grey()),
        Span::styled("──", dark),
    ])
}
