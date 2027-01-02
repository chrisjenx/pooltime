//! The page's lines, from the top: the questions, what came since the owner was last here, what they
//! asked for, and one line each for the rest.

mod decides;
mod itself;
mod needs;
mod scripts;
mod setup;
mod since;
pub(super) mod work;

pub(super) use itself::{first_of_more, NoTurn};

use std::collections::BTreeMap;
use std::time::Instant;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

pub use self::needs::head;
use self::needs::Counted;
pub use self::since::tray;
use super::super::allow::Drawn;
use super::super::app::App;
use super::super::input::Input;
use super::super::model::{age, plain, wrap};
use super::super::news::cut;
use super::super::ui::{grey, AMBER, DARK_GREY, GREEN, LAVENDER, RED};
use super::data::{self, Read};
use super::links::{self, Files};
use super::{asked::Reading, message, need, Fold, Held, HeldState, Key, Need, Page, Shut, Spot};
use crate::fleet::list::closing::Closing;
use crate::fleet::list::levels::Area;
use crate::fleet::list::state::{State, Stood};
use crate::fleet::list::{Question, Running, Source};

/// Under this many rows the questions beside the open one are one line, and the field has one rule.
pub const SMALL: usize = 20;
/// Under this many there is no blank row inside a question.
pub const LOW: usize = 30;
/// Under this many columns there is no room for more than a title.
pub const NARROW: usize = 60;
/// From this many columns rows say all they can, in long words.
pub const WIDE: usize = 100;
/// At the end of an answer's row, before its age or the way to change it.
const UNREAD: &str = "sent to the assistant · not read yet for 59m";

/// Where a line belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Needs,
    Since,
    Work,
    Assistant,
    // The assistant's own page, in place of the others.
    Itself,
    Decides,
    Ways,
    Sessions,
    /// The answers to the page of a set-up.
    Answers,
}

impl Part {
    /// What it is called where it is further down.
    pub fn name(self) -> Option<&'static str> {
        Some(match self {
            Part::Needs => "for you",
            Part::Since => "since you were here",
            Part::Work => "work",
            Part::Assistant => "the assistant",
            Part::Decides => "what it may decide",
            Part::Ways => "how work gets done",
            Part::Sessions => "its sessions",
            _ => return None,
        })
    }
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

/// The name of a group within a part, which stands back behind the part's.
fn group_name() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

pub(super) fn bold() -> Style {
    Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
}

/// So many lines of a question that is too long for the window stand there at first.
const START: usize = 6;
/// And so many of a plan that is longer than those.
const PLAN: usize = 2;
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
    /// The session whose files the text being built names, and the addresses of its links.
    files: Option<String>,
    urls: Vec<links::Url>,
    /// The open prompt, once it is among them.
    prompt: Option<Drawn>,
    /// How each request stands, and in which group its row is.
    states: BTreeMap<u64, Stood>,
    groups: Vec<(u64, State)>,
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
            part: Part::Needs,
            group: 0,
            out: Vec::new(),
            files: None,
            urls: Vec::new(),
            prompt: None,
            states: data::states(app, read, at),
            groups: Vec::new(),
        }
    }

    /// How much there is of what the top row counts.
    pub fn counts(&mut self) -> Counted {
        self.groups = self.groups();
        self.all_counts()
    }

    /// The lines, the open prompt as it is in them, and the addresses of their links.
    pub fn build(mut self) -> (Vec<Row>, Option<Drawn>, Vec<links::Url>) {
        if let Some(find) = &self.page.find {
            self.found_by(&find.text.trim().to_lowercase());
            return (self.out, None, self.urls);
        }
        if self.page.behind.is_some() {
            self.itself();
            return (self.out, None, self.urls);
        }
        self.needs_you();
        self.since();
        self.work();
        self.leads_to_itself();
        (self.out, self.prompt, self.urls)
    }

    /// The paths that the text being built names.
    fn files(&mut self) -> Files<'_> {
        Files {
            app: self.app,
            session: self.files.as_deref(),
            urls: &mut self.urls,
        }
    }

    /// `rows` of `source`, the paths in it linked.
    fn linked(&mut self, rows: Vec<String>, source: &str, style: Style) -> Vec<Vec<Span<'static>>> {
        let rows = rows.into_iter().map(|l| vec![Span::styled(l, style)]);
        let mut rows: Vec<_> = rows.collect();
        let found = self.files().text(source);
        links::carry(&mut rows, source, &found);
        rows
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
        // On the assistant's own page only its parts are groups.
        if self.page.behind.is_none() {
            self.group += 1;
        }
    }

    /// The rule of a part: its name, and at its end what stands in its columns.
    fn band(&mut self, name: &str, style: Style, label: &str) {
        let dark = Style::new().fg(DARK_GREY);
        let mut line = vec![
            Span::raw(" "),
            Span::styled(name.to_owned(), style),
            Span::raw(" "),
        ];
        let end = format!(" {label} ");
        let room = self.width.saturating_sub(1 + width(&line));
        match label.is_empty() || end.width() + 5 > room {
            true => line.push(Span::styled("─".repeat(room), dark)),
            false => {
                let fill = "─".repeat(room - end.width() - 2);
                line.push(Span::styled(fill, dark));
                line.push(Span::styled(end, grey()));
                line.push(Span::styled("──", dark));
            }
        }
        self.group += 1;
        self.push(Line::from(fit(line, self.width)), None);
        self.out.last_mut().expect("just pushed").heads = true;
    }

    /// An empty row before a part, in a window with room for that.
    fn part_gap(&mut self) {
        if self.height >= LOW {
            self.gap();
        }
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

    /// Who asks `r`, and since when.
    fn asker(&self, r: &super::Row) -> Vec<Span<'static>> {
        match r.who.is_empty() {
            true => self.who("the assistant", r.at),
            false => self.who(&r.who, r.at),
        }
    }

    fn text(&mut self, text: &str, indent: usize, style: Style, spot: Option<Spot>) {
        let rows = wrap(text, self.width.saturating_sub(indent + 1));
        for l in self.linked(rows, text, style) {
            let line = [vec![Span::raw(" ".repeat(indent))], l].concat();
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
    }

    fn closed(&mut self, r: &super::Row) {
        let spot = Spot::Question(r.key.clone());
        if self.app.waits(&r.key) {
            let mut left = self.sign(&spot, "?", Style::new().fg(AMBER));
            left.push(Span::styled(
                r.title.clone(),
                self.style(&spot, Style::new()),
            ));
            if let Some(Shut::Offline(m)) = self.app.shut_now(&r.key) {
                let text = format!("  {} is offline", plain(&m));
                left.push(Span::styled(text, grey()));
            }
            let line = ends(left, self.asker(r), self.width);
            return self.push(line, Some(spot));
        }
        let held = self.app.held(&r.key);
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
                Some(q) => self.read_yet(q),
                None => right(self),
            };
            return self.ended(&spot, ("–", grey()), &r.title, (how, grey()), right, 0);
        }
        let right = match (held, q) {
            (Some(h), _) => self.on_its_way(h, &r.key),
            (None, Some(q)) => self.read_yet(q),
            (None, None) => Vec::new(),
        };
        // As much as is said there at most, so that the row stays as it is once that is gone.
        let most = UNREAD.width();
        let answer = (answer, Style::new());
        self.ended(&spot, ("✓", green()), &r.title, answer, right, most);
    }

    /// Whether the assistant has read the answer to `q`, for the end of its row.
    fn read_yet(&self, q: &Question) -> Vec<Span<'static>> {
        if q.taken() {
            return vec![Span::styled("the assistant has read it", grey())];
        }
        let since = q.answer.as_ref().map_or(self.at, |a| a.at);
        let ago = match self.at.saturating_sub(since) {
            0..60_000 => String::new(),
            _ => format!(" for {}", age(self.at, Some(since))),
        };
        self.unread("the assistant", &ago)
    }

    fn unread(&self, who: &str, ago: &str) -> Vec<Span<'static>> {
        let long = format!("sent to {who} · not read yet{ago}");
        // The question is what the row is about.
        let fits = long.width() <= self.width / 2;
        let text = if fits {
            long
        } else {
            format!("not read yet{ago}")
        };
        vec![Span::styled(text, grey())]
    }

    /// Where an answer to `key` is, for the end of its row.
    fn on_its_way(&self, h: &Held, key: &Key) -> Vec<Span<'static>> {
        match h.state {
            HeldState::Waiting if h.tried.is_some() => {
                vec![Span::raw("not confirmed yet, tried again")]
            }
            HeldState::Waiting => vec![Span::raw(format!("waits for {}", self.away(key)))],
            // Until the list has it, it can't be changed.
            HeldState::New | HeldState::Sending | HeldState::Sent(_) => {
                vec![Span::styled("on its way", grey())]
            }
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
            let has = match &r.key {
                Key::Dialog(..) | Key::Need(_, Need::Text(_) | Need::Plan(_)) => "has read it",
                _ => "has it",
            };
            let right = match own && !r.who.is_empty() {
                true if self.app.unread_there(&r.key) => {
                    vec![Span::styled("sent · not read yet", grey())]
                }
                true => vec![Span::styled(format!("{} {has}", r.who), grey())],
                false => right,
            };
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
        // What is over stays grey, also under the cursor.
        left.push(Span::styled(cut(title, room), grey()));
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
        let right = self.asker(r);
        let asks = self.page.asks(&r.key);
        let q = match &r.key {
            Key::Asked(n) => self.read.whole.questions.get(n).cloned(),
            _ => asks.map(|a| a.question()),
        };
        // One that is only shown has all of its questions below each other.
        let (at, of) = asks.filter(|a| a.whole()).map_or((1, 1), |a| a.place());
        // The answers to a dialog's other questions stand over the open one: they go together.
        for (i, title, answer) in asks.map_or(Vec::new(), |a| a.answered()) {
            let spot = Spot::Step(r.key.clone(), i);
            let answer = (answer, Style::new());
            self.ended(&spot, ("✓", green()), &title, answer, Vec::new(), 0);
        }
        let name = match (&q, asks) {
            (Some(q), Some(_)) if matches!(r.key, Key::Dialog(..)) => &q.text,
            _ => &r.title,
        };
        let for_good = q.as_ref().is_some_and(|q| q.for_good);
        let place = match of {
            0 | 1 => String::new(),
            of => format!("   question {at} of {of}"),
        };
        let beside = 4 + place.width() + width(&right).max(6);
        // Whose files its words name: the session that asks, or the list's assistant.
        self.files = match r.key.session() {
            Some(id) => Some(id.to_owned()),
            None => self.read.whole.about.assistant.clone(),
        };
        let title = wrap(name, self.width.saturating_sub(beside));
        let mut title = self.linked(title, name, bold());
        if title.is_empty() {
            title.push(vec![Span::styled(String::new(), bold())]);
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
            left.extend(t);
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
        self.files = None;
        if self.height >= LOW {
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
            }
            _ if s.offline_since.is_some() => {
                let text = Shut::Offline(s.machine.clone()).says(false);
                small(self, &text, Style::new().fg(AMBER));
            }
            Key::Dialog(..) | Key::Need(..) if s.info.moving.is_some() => {
                small(self, &Shut::Moving.says(false), Style::new().fg(AMBER));
            }
            // What it asks can't be read either.
            Key::Dialog(..) | Key::Need(..)
                if self.app.peeks(s).is_err() && !self.app.dialog_here(key) =>
            {
                let old = self.app.peeks(s).err();
                let why = self.app.shut_now(key).filter(|w| *w != Shut::Alone).or(old);
                self.why_not(key, &why.unwrap_or(Shut::Alone), head);
            }
            Key::Dialog(..) | Key::Need(..) => {
                let what = match key {
                    Key::Dialog(..) => "asks",
                    _ => "wrote",
                };
                let Some(Reading::Failed(why, _)) = self.page.reading.get(key) else {
                    return small(self, &format!("reading what it {what}…"), grey());
                };
                let text = format!("What it {what} could not be read: {}.", plain(why));
                small(self, &text, Style::new().fg(AMBER));
                small(self, "Trying again…", grey());
            }
            _ if self.app.on_board(key).is_some() => {
                let spot = Spot::Pictures(key.clone());
                let line = vec![
                    self.lead(&spot, 1, 3),
                    Span::styled(
                        "▣ See all of it, and answer it",
                        self.style(&spot, Style::new()),
                    ),
                    Span::styled("   in your browser", grey()),
                ];
                self.push(Line::from(fit(line, self.width)), Some(spot));
            }
            _ => small(
                self,
                "→ opens its session. ← brings you back.",
                Style::new(),
            ),
        }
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
            let mut spans = line.spans.clone();
            for (_, before, text, cells) in d.call.iter().filter(|c| c.0 == i) {
                let found = self.files().text(text);
                let here = found.into_iter().filter_map(|(at, n)| {
                    let from = at.start.max(cells.start);
                    let to = at.end.min(cells.end);
                    let at = |c| before + c - cells.start;
                    (from < to).then(|| (at(from)..at(to), n))
                });
                links::put(&mut spans, &here.collect::<Vec<_>>());
            }
            let spans = [vec![Span::raw(" ".repeat(indent))], spans].concat();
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
    fn asked_by_list(
        &mut self,
        key: &Key,
        q: &Question,
        start: usize,
        rest: Vec<Vec<Span<'static>>>,
    ) {
        let head = Spot::Question(key.clone());
        let blank = self.height >= LOW;
        let all = self.page.all.contains(key);
        let mut detail = rest;
        let plan = matches!(key, Key::Need(_, Need::Plan(_)));
        if plan {
            let room = self.width.saturating_sub(4);
            detail.extend(message::rows(&q.detail, room, &mut self.files()));
        }
        for l in q.detail.lines().filter(|_| !plan) {
            match l.trim().is_empty() {
                true => detail.push(Vec::new()),
                // A session's question is shown as it stands: that is what is answered.
                false if key.session().is_some() => {
                    let l = need::visible(l).replace(char::is_control, " ");
                    let rows = wrap(&l, self.width.saturating_sub(4));
                    detail.extend(self.linked(rows, &l, Style::new()));
                }
                false => {
                    let mut rows = marked(l, self.width.saturating_sub(4));
                    // As `marked` reads it.
                    let plain = l.replace("**", "`");
                    let found = self.files().text(&plain);
                    links::carry(&mut rows, &plain, &found);
                    detail.extend(rows);
                }
            }
        }

        let belongs = self.page.asks(key).and_then(|a| a.belongs());
        if let Some(b) = belongs.filter(|b| !b.said.is_empty()) {
            // A command and why it is wanted stand together.
            if !detail.is_empty() && !matches!(key, Key::Session(_)) {
                detail.push(Vec::new());
            }
            let room = self.width.saturating_sub(6);
            let rows = message::rows(&need::visible(&b.said), room, &mut self.files());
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
        let shut = self.page.asks(key).and_then(|a| a.why_not().cloned());
        if let (None, true) = (&shut, self.page.asks(key).is_some_and(|a| !a.takes())) {
            let now = self.page.asks(key);
            let now = now.and_then(|a| a.only_there.clone().or(a.shut.clone()));
            let text = match now {
                Some(why @ (Shut::Offline(_) | Shut::Moving | Shut::Long)) => why.says(false),
                _ => "Its session takes no answer from here right now: → opens it.".into(),
            };
            self.text(&text, 3, Style::new().fg(AMBER), Some(head.clone()));
        }
        if shut.is_none() && self.page.asks(key).is_some_and(|a| a.cut) {
            let text =
                "Only its start is here, so you can say yes only in the session: → opens it.";
            self.text(text, 3, Style::new().fg(AMBER), Some(head.clone()));
        }
        let first = self.out.len();
        match &shut {
            Some(why) => self.only_shown(key, q, why, &head),
            None => self.choices(key, q, all, usize::MAX),
        }
        let mut folded = 0;
        let title = before.len() - start;
        if !all && shut.is_none() && title + usize::from(blank) + self.out.len() > self.room {
            let whole = self.out.split_off(first).len();
            self.choices(key, q, all, FOLDED);
            folded = whole + first - self.out.len();
        }
        let after = std::mem::replace(&mut self.out, before);

        let used = self.out.len() - start + usize::from(blank) + after.len();
        let left = self.room.saturating_sub(used).max(1);
        // What a session wrote last says what it waits for: its end stays, and the rest is above that.
        let wrote = matches!(key, Key::Need(..) | Key::Session(_)) && !plan;
        let long = detail.len() > left || (plan || wrote) && detail.len() > START;
        if let (true, true, false) = (wrote, long, all) {
            let most = left.saturating_sub(1).clamp(1, START);
            return self.end_of_it(key, detail, (most, folded), blank, after);
        }
        let most = if plan { PLAN } else { START };
        let shown = match long && !all {
            true => left.saturating_sub(1).clamp(1, most),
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
        detail.truncate(shown);
        let bare = detail.is_empty() && shut.is_some();
        self.detail(detail, &head);
        let cut = self.page.asks(key).is_some_and(|a| a.cut);
        self.all_of_it(key, if cut { "that is here" } else { "of it" }, more);
        if blank && !bare {
            self.gap();
        }
        self.out.extend(after);
    }

    fn detail(&mut self, rows: Vec<Vec<Span<'static>>>, head: &Spot) {
        let white = Style::new().fg(Color::White);
        for l in rows {
            let l = l.into_iter().map(|mut s| {
                s.style = white.patch(s.style);
                s
            });
            let line: Vec<_> = [Span::raw("   ")].into_iter().chain(l).collect();
            self.push(line, Some(head.clone()));
        }
    }

    /// The way to all `what`, where `more` lines of it aren't there.
    fn all_of_it(&mut self, key: &Key, what: &str, more: usize) {
        let label = match more {
            0 => return,
            1 => format!("Show all {what}, 1 more line"),
            n => format!("Show all {what}, {n} more lines"),
        };
        let spot = Spot::All(key.clone());
        let line = vec![
            self.lead(&spot, 1, 3),
            Span::styled(format!("▸ {label}"), self.style(&spot, Style::new())),
        ];
        self.push(line, Some(spot));
    }

    /// Of what a session wrote the last paragraph, at most `most` rows of it, under the way to the rest.
    /// `folded`: so many rows of the choices aren't there either.
    fn end_of_it(
        &mut self,
        key: &Key,
        mut rows: Vec<Vec<Span<'static>>>,
        (most, folded): (usize, usize),
        blank: bool,
        after: Vec<Row>,
    ) {
        let bare = |l: &Vec<Span>| l.iter().all(|s| matches!(s.content.trim(), "" | "│"));
        let last = rows.iter().rposition(bare).map_or(0, |i| i + 1);
        let from = last.max(rows.len().saturating_sub(most));
        let end = rows.split_off(from);
        self.all_of_it(key, "it wrote", rows.len() + folded);
        self.detail(end, &Spot::Question(key.clone()));
        if blank {
            self.gap();
        }
        self.out.extend(after);
    }

    /// The choices of something that can't be answered here, without their numbers, and `why` that is.
    fn only_shown(&mut self, key: &Key, q: &Question, why: &Shut, head: &Spot) {
        let others = self.page.asks(key).map_or(Vec::new(), |a| a.others());
        for (i, q) in [q.clone()].into_iter().chain(others).enumerate() {
            if i > 0 {
                self.text(&plain(&q.text), 3, bold(), Some(head.clone()));
            }
            for o in &q.options {
                self.unnumbered(
                    &plain(&need::visible(&o.label)),
                    &plain(&need::visible(&o.text)),
                    head,
                );
            }
            if self.height >= LOW && !q.options.is_empty() {
                self.gap();
            }
        }
        self.why_not(key, why, head);
    }

    /// A choice that can't be made here: what is said about it beside a short label, else under it.
    fn unnumbered(&mut self, label: &str, text: &str, head: &Spot) {
        let white = Style::new().fg(Color::White);
        let beside = label.width() <= 12 && !text.is_empty();
        let indent = if beside { 3 + label.width() + 2 } else { 5 };
        if !beside {
            self.text(label, 3, white, Some(head.clone()));
        }
        let rows = wrap(text, self.width.saturating_sub(indent + 1));
        for (i, l) in self.linked(rows, text, white).into_iter().enumerate() {
            let lead = match beside && i == 0 {
                true => format!("   {label}  "),
                false => " ".repeat(indent),
            };
            let line = [vec![Span::styled(lead, white)], l].concat();
            self.push(Line::from(line).style(white), Some(head.clone()));
        }
    }

    /// That what `key` is can't be answered here, and `why`.
    fn why_not(&mut self, key: &Key, why: &Shut, head: &Spot) {
        let text = match (why, key) {
            (Shut::Offline(_), _) => why.says(false),
            (_, Key::Need(_, Need::Text(_) | Need::Flag(_))) => {
                format!("{} → opens it.", why.says(false))
            }
            _ => {
                let s = key.session().and_then(|id| data::session(self.app, id));
                let yes = !matches!(key, Key::Dialog(..))
                    && s.is_some_and(|s| super::super::allow::at_a_prompt(&s.info));
                let then = "→ opens it, and this question is what you see there.";
                format!("{} {then}", why.says(yes))
            }
        };
        self.text(&text, 3, Style::new().fg(AMBER), Some(head.clone()));
    }

    /// What the yes to `q` lets the assistant do, beside what it asks.
    fn leave(&mut self, q: &Question, head: &Spot) {
        // That it can't be undone stands beside its title.
        let said = |a: &&Area| q.for_good && **a == Area::Irreversible;
        let areas = q.areas.keys().filter(|a| !said(a));
        let areas: Vec<_> = areas.map(|a| a.name()).collect();
        if let Some(n) = q.yes.filter(|_| !areas.is_empty()) {
            let text = format!("With {n} you also say yes to: {}", areas.join(", "));
            self.text(&text, 3, grey(), Some(head.clone()));
        }
    }

    /// The pictures, and what is to be copied.
    fn seen_first(&mut self, key: &Key, q: &Question) {
        let asks = self.page.asks(key);
        let (theirs, files) =
            asks.map_or_else(Default::default, |a| (a.files(true), a.files(false)));
        let pictures = q.pictures.len() + theirs.len();
        // What only its session can answer has no page in the browser.
        let opens = !matches!(key, Key::Session(_));
        if opens && pictures + files.len() > 0 {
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
            let more = Span::styled("   in your browser", grey());
            if width(&line) + more.width() <= self.width {
                line.push(more);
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
            let label = self.linked(label, &o.label, style);
            for (i, l) in label.iter().enumerate() {
                let lead = match i {
                    0 => {
                        let n = Span::styled(format!("{n} {sign}"), style);
                        vec![self.lead(&spot, 1, 3), n]
                    }
                    _ => vec![Span::raw(" ".repeat(5 + boxed))],
                };
                let mut line = [lead, l.clone()].concat();
                if q.pick == Some(n) && i + 1 == label.len() {
                    let why = format!("✦ the assistant's pick: {}", plain(&q.why));
                    let fits = width(&line) + 2 + why.width() < self.width;
                    if self.width < NARROW && !all {
                        line.push(Span::styled("  ✦ its pick", green()));
                        self.push(line, Some(spot.clone()));
                        // In the smallest windows the choices come first.
                        if self.height >= SMALL {
                            self.text(&plain(&q.why), 7, green(), Some(spot.clone()));
                        }
                        continue;
                    } else if fits {
                        let said = vec![format!("  {why}")];
                        line.extend(self.linked(said, &why, green()).concat());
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
                let rows = few(wrap(&text, room), room);
                for l in self.linked(rows, &text, grey()) {
                    let line = [vec![Span::raw(" ".repeat(indent))], l].concat();
                    self.push(line, Some(spot.clone()));
                }
            }
            self.once_more(key, Some(n), &spot);
        }
        let n = q.options.len() + 1;
        let spot = Spot::Choice(key.clone(), n);
        let style = self.style(&spot, Style::new());
        let lead = vec![
            self.lead(&spot, 1, 3),
            Span::styled(format!("{n} ✎ "), style),
        ];
        let typed = self.page.words.own.get(key);
        let hint = match key {
            Key::Need(_, Need::Plan(_)) => "No, this should be different",
            _ => "In my own words",
        };
        self.typed(lead, typed, hint, style, spot.clone());
        self.once_more(key, None, &spot);
    }

    /// Under the answer that can't be undone, once `enter` was pressed on it: that nothing went out yet.
    fn once_more(&mut self, key: &Key, picked: Option<usize>, spot: &Spot) {
        let asks = (self.page.sure.as_ref())
            .filter(|(it, _)| *key == Key::Asked(it.question) && it.picked == picked);
        if let Some((it, _)) = asks {
            let text = match it.clicked {
                true => "Not sent yet, as it can't be undone: click once more to send it.",
                false => "Not sent yet, as it can't be undone: enter once more sends it.",
            };
            self.text(text, 5, Style::new().fg(AMBER), Some(spot.clone()));
        }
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
        self.part = Part::Work;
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
                self.answered(*n);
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
    let first = below.split(" · ").next().unwrap_or_default();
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
