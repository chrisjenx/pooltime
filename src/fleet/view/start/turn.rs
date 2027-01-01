//! The box of an assistant that works or is paused (#658): pause it or let it go on, turn it off, or see what
//! was approved. What each does stands beside it, and the first press only opens the box.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::model::{work_group, wrap, Group, RowId};
use super::super::news::cut;
use super::super::ui::assistant_row;
use super::draw::{amber, bold, lit, Text, Weight};
use super::*;

/// The widest that the box is, with its frame.
const WIDE: usize = 86;
/// Under this many columns what a choice does stands under its name.
const NARROW: usize = 56;
/// The columns of a choice's name.
const NAME: usize = 11;

/// The assistant that the box is for.
#[derive(Clone, Debug)]
pub(super) struct Turning {
    pub list: String,
    /// What it was when the choices came up: they are to that.
    was: Running,
    /// What they pressed.
    to: Option<Running>,
    /// How it was then: the lists may have it changed before the answer comes.
    pressed: Option<Box<Head>>,
}

fn sessions(n: usize) -> String {
    match n {
        1 => "1 session".into(),
        n => format!("{n} sessions"),
    }
}

/// Why it isn't as they pressed.
fn not(to: Running) -> &'static str {
    match to {
        Running::Paused => "not paused",
        Running::Off => "not turned off",
        _ => "not resumed",
    }
}

impl Turning {
    fn rows(&self) -> Vec<Row> {
        let first = match self.was {
            Running::Paused => row_of(Choice::Turn(Running::On), "Resume", ""),
            _ => row_of(Choice::Turn(Running::Paused), "Pause", ""),
        };
        let off = row_of(Choice::Turn(Running::Off), "Turn off", "");
        vec![first, off, row_of(Choice::SetUp, "Set-up", "")]
    }
}

impl App {
    /// Whether the box is for `h`: one that was approved, on a server that says which sessions are its.
    fn can_turn(h: &Head) -> bool {
        let works = matches!(h.running, Running::On | Running::Paused);
        works && h.setup.is_some() && h.sessions.is_some()
    }

    /// Whether list `id` has one that can be paused or turned off.
    pub(in super::super) fn turns(&self, id: &str) -> Option<&Head> {
        self.heads().iter().find(|h| h.id == id && App::can_turn(h))
    }

    /// How many of the sessions that `h` started are at work.
    pub(in super::super) fn at_work(&self, h: &Head) -> usize {
        let its = h.sessions.iter().flatten();
        let its = its.filter_map(|id| self.snap.sessions.iter().find(|s| s.info.is(id)));
        its.filter(|s| s.offline_since.is_none() && work_group(&s.info) == Group::Working)
            .count()
    }

    /// How many sessions become theirs when `h` is turned off.
    fn its_sessions(&self, h: &Head) -> usize {
        h.sessions.iter().flatten().count()
    }

    /// `ctrl+x` on an assistant that was approved opens the box. Whether it is one.
    pub(in super::super) fn ask_to_turn(&mut self, s: &FleetSession, now: Instant) -> bool {
        let id = self.list_of(s).map(|h| h.id.clone());
        id.is_some_and(|id| self.ask_to_turn_list(&id, now))
    }

    pub(in super::super) fn ask_to_turn_list(&mut self, list: &str, now: Instant) -> bool {
        let Some(was) = self.turns(list).map(|h| h.running) else {
            return false;
        };
        let what = Turning {
            list: list.to_owned(),
            was,
            to: None,
            pressed: None,
        };
        self.show(Screen::new(Show::Turn(what), now));
        true
    }

    /// The lists are others: the box says what can be chosen now, and goes with its assistant.
    pub(in super::super) fn turn_follow(&mut self, now: Instant) {
        let Some(s) = &self.start.screen else { return };
        let Show::Turn(what) = &s.show else { return };
        if s.going.is_some() {
            return;
        }
        let Some(is) = self.turns(&what.list).map(|h| h.running) else {
            return self.close_start(now);
        };
        if let Some(s) = &mut self.start.screen {
            if let Show::Turn(what) = &mut s.show {
                if what.was != is {
                    what.was = is;
                    s.anew(now);
                }
            }
        }
    }

    /// Turn it `to` that. Nothing is so until the server said it.
    pub(super) fn turn(&mut self, to: Running, now: Instant) {
        let Some(Show::Turn(what)) = self.start.screen.as_ref().map(|s| &s.show) else {
            return;
        };
        let is = self.turns(&what.list).cloned().map(Box::new);
        let Some(s) = &mut self.start.screen else {
            return;
        };
        let Show::Turn(what) = &mut s.show else {
            return;
        };
        // Off is for good and on lets it work again: all of that has to have been there to read.
        let why = match within(Some(s.came_up), now, TOO_SOON) {
            true => Some("enter again"),
            false if to != Running::Paused && s.cut.get() => {
                Some("make the window larger to read it all")
            }
            false => None,
        };
        if let Some(why) = why {
            s.note = Some((format!("{}: {why}", not(to)), now));
            return;
        }
        what.to = Some(to);
        what.pressed = is;
        (s.going, s.trouble) = (Some(now), None);
        let list = what.list.clone();
        self.start.out.push(Do::Turn { list, to });
    }

    /// What was approved, to change it.
    pub(super) fn open_set_up(&mut self, now: Instant) {
        let screen = self.start.screen.take();
        let Some(Show::Turn(what)) = screen.map(|s| s.show) else {
            return;
        };
        self.open_decides(what.list, now);
    }

    /// The server's answer: why its machine hasn't done so yet, if it hasn't; or why it isn't so, none when
    /// nobody knows.
    pub(super) fn turned(
        &mut self,
        list: &str,
        to: Running,
        got: Result<Option<String>, Option<String>>,
        now: Instant,
    ) {
        self.lists_changed();
        let its = |s: &&mut Screen| matches!(&s.show, Show::Turn(w) if w.list == list);
        let head = self.heads().iter().find(|h| h.id == list).cloned();
        let waits = match got {
            Ok(waits) => waits,
            Err(why) => {
                let why = match why {
                    Some(why) => format!("It is {}: {why}.", not(to)),
                    None => {
                        "No answer from the fleet server. Its row says whether it is so.".into()
                    }
                };
                let Some(s) = self.start.screen.as_mut().filter(its) else {
                    return self.set_status(why, true, now);
                };
                s.going = None;
                if let Show::Turn(what) = &mut s.show {
                    (what.to, what.pressed) = (None, None);
                }
                s.trouble = Some(why.clone());
                s.anew(now);
                // It may be so all the same, and the lists may have said so meanwhile.
                self.turn_follow(now);
                if !self
                    .start
                    .screen
                    .as_ref()
                    .is_some_and(|s| matches!(s.show, Show::Turn(_)))
                {
                    self.set_status(why, true, now);
                }
                return;
            }
        };
        let mut before = None;
        if let Some(s) = self.start.screen.as_mut().filter(its) {
            if let Show::Turn(what) = &mut s.show {
                before = what.pressed.take();
            }
            self.start.screen = None;
        }
        let Some(h) = before.map(|h| *h).or(head) else {
            return;
        };
        let n = self.its_sessions(&h);
        self.is_turned(list, to);
        if to == Running::Off {
            let again = self.start.here.project();
            let again = again.is_some_and(|p| p.eq_ignore_ascii_case(&h.project));
            if again && self.offers_set_up() {
                self.select(&RowId::SetUp);
            }
        }
        let title = &h.title;
        let is = match to {
            Running::Paused => format!("The assistant for {title} is paused"),
            Running::Off => format!("The assistant for {title} is off"),
            _ => format!("The assistant for {title} goes on"),
        };
        match (waits, to, n) {
            (Some(why), Running::On, _) => {
                self.set_status(format!("{is} as soon as it can: {why}."), false, now);
            }
            (Some(why), ..) => {
                self.set_status(format!("{is}, but not stopped yet: {why}."), false, now);
            }
            (None, Running::Off, 1) => {
                self.set_done(format!("{is}. Its session is yours now."), now);
            }
            (None, Running::Off, n) if n > 1 => {
                self.set_done(format!("{is}. Its {n} sessions are yours now."), now);
            }
            (None, ..) => self.set_done(format!("{is}."), now),
        }
    }

    /// What of its sessions is going on, in a few words.
    pub(in super::super) fn sessions_say(&self, h: &Head) -> Option<String> {
        let (n, paused) = (self.at_work(h), h.running == Running::Paused);
        let does = if paused { "finishing" } else { "at work" };
        let work = (n > 0).then(|| format!("{} {does}", sessions(n)));
        match (paused, work) {
            (true, Some(w)) => Some(format!("paused · {w}")),
            (true, None) => Some("paused".into()),
            (false, w) => w,
        }
    }

    /// What choice `c` of the box does.
    fn turn_does(&self, h: &Head, c: &Choice) -> String {
        match c {
            Choice::Turn(Running::Paused) => {
                let work = match self.at_work(h) {
                    0 => String::new(),
                    1 => " The session at work finishes what it is doing.".into(),
                    n => format!(" The {n} sessions at work finish what they are doing."),
                };
                let asks = match self.its_sessions(h) {
                    0 => "",
                    _ => " What its sessions ask you stands under Needs input.",
                };
                format!("It starts, merges and removes nothing until you resume.{work}{asks}")
            }
            Choice::Turn(Running::Off) => {
                let its = match self.its_sessions(h) {
                    0 => "Open pull requests".to_owned(),
                    1 => "Its session becomes yours, and open pull requests".into(),
                    n => format!("Its {n} sessions become yours, and open pull requests"),
                };
                format!(
                    "It ends. {its} stay open for you to merge. Nothing is deleted, and its list is kept."
                )
            }
            Choice::Turn(_) => {
                "It goes on where it was, with what you said and answered meanwhile.".into()
            }
            _ => "See or change what you approved: how work gets done, and what it decides.".into(),
        }
    }
}

pub(super) fn rows(what: &Turning) -> Vec<Row> {
    what.rows()
}

/// What stands in place of what the keys do while it is on its way.
pub(super) fn going(what: &Turning) -> Option<String> {
    let does = match what.to? {
        Running::Paused => "Pausing it…",
        Running::Off => "Turning it off…",
        _ => "Resuming it…",
    };
    Some(format!("{does} · esc to go back"))
}

/// A row of the box, `inner` columns wide between its sides.
fn side(spans: Vec<Span<'static>>, inner: usize) -> Line<'static> {
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    let mut out = vec![Span::styled("  │ ", super::draw::grey())];
    out.extend(spans);
    out.push(Span::raw(" ".repeat(inner.saturating_sub(used))));
    out.push(Span::styled(" │", super::draw::grey()));
    Line::from(out)
}

/// The assistant's row as the list has it, and the box under it.
pub(super) fn draw(t: &mut Text, app: &App, s: &Screen, what: &Turning, width: usize) {
    let pressed = what.pressed.as_deref();
    let Some(h) = pressed.or_else(|| app.turns(&what.list)) else {
        return;
    };
    let its = app
        .snap
        .sessions
        .iter()
        .find(|s| app.list_of(s).is_some_and(|l| l.id == h.id));
    if let Some(its) = its {
        let title = Line::styled(format!("  {}", Group::Assistants.title()), bold());
        t.push(title, Weight::What);
        t.push(assistant_row(app, its, width, t.now_ms), Weight::What);
        t.push(Line::default(), Weight::What);
    }
    let inner = WIDE.min(width.saturating_sub(4)).saturating_sub(4).max(8);
    let line = |ends: [&str; 2]| {
        let text = format!("  {}{}{}", ends[0], "─".repeat(inner + 2), ends[1]);
        Line::styled(text, super::draw::grey())
    };
    t.push(line(["┌", "┐"]), Weight::Blank);
    let title = cut(&format!("Assistant for {}", h.title), inner);
    let left = inner.saturating_sub(title.width() + 3);
    let mut head = vec![Span::styled(title, bold())];
    if let Some(says) = app.sessions_say(h).filter(|t| t.width() <= left) {
        head.push(Span::styled(format!("   {says}"), super::draw::grey()));
    }
    t.push(side(head, inner), Weight::Must);
    for l in s.trouble.iter().flat_map(|why| wrap(why, inner)) {
        t.push(side(vec![Span::styled(l, amber())], inner), Weight::Must);
    }
    t.push(side(Vec::new(), inner), Weight::Blank);
    let narrow = inner < NARROW;
    for (i, r) in what.rows().into_iter().enumerate() {
        let at = s.at == i && what.to.is_none()
            || what.to.is_some_and(|to| r.choice == Choice::Turn(to));
        let mut lead = vec![
            Span::styled(if at { "❯ " } else { "  " }, lit()),
            Span::styled(
                format!("{:<NAME$}", r.says),
                if at { lit() } else { Style::new() },
            ),
        ];
        let style = if at {
            Style::new().fg(Color::White)
        } else {
            super::draw::grey()
        };
        let col = if narrow { 4 } else { 2 + NAME };
        if narrow {
            let lead = std::mem::take(&mut lead);
            t.pick(side(lead, inner), i);
        }
        let does = app.turn_does(h, &r.choice);
        for l in wrap(&does, inner.saturating_sub(col)) {
            let mut spans = std::mem::take(&mut lead);
            if spans.is_empty() {
                spans.push(Span::raw(" ".repeat(col)));
            }
            spans.push(Span::styled(l, style));
            t.pick(side(spans, inner), i);
        }
    }
    t.push(line(["└", "┘"]), Weight::Blank);
}
