//! What needs the owner: all that they can press, and nothing else. First what waits for their answer,
//! then what is finished and only wants their yes.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::super::model::{plain, wrap};
use super::super::super::news::cut;
use super::super::super::ui::{grey, AMBER};
use super::super::{data, press, Open, Spot};
use super::{bold, ends, fit, green, group_name, width, Builder, Part, LOW, NARROW};
use crate::fleet::list::state::State;

fn amber() -> Style {
    Style::new().fg(AMBER)
}

impl Builder<'_> {
    pub(super) fn needs_you(&mut self) {
        self.part = Part::Needs;
        let steps = self.at_state(State::Pass);
        let finished = self.at_state(State::Close);
        let whole = &self.read.whole;
        let coming = whole.decisions.values().any(|d| d.waits(self.at));
        let asked = !self.page.rows.is_empty() || !self.page.changes.is_empty() || coming;
        let unknown = self.unknown_changes() > 0;
        if !asked && steps.is_empty() && finished.is_empty() && !unknown {
            return self.nothing();
        }
        // Amber says that something waits: not where all that stands here is over.
        let c = self.all_counts();
        let style = match c.answer + c.close + usize::from(unknown) {
            0 => bold(),
            _ => amber().add_modifier(Modifier::BOLD),
        };
        let label = match self.width {
            NARROW.. => "who asks · since",
            _ => "since",
        };
        self.band("Needs you", style, label);
        self.questions();
        self.changes();
        for n in steps {
            self.step_of_theirs(n);
        }
        if !finished.is_empty() {
            self.finished(&finished);
        }
    }

    /// Nothing waits for them, or nothing is there at all.
    fn nothing(&mut self) {
        let r = &self.read.whole.requests;
        let empty = !r.values().any(|r| r.closed_at.is_none());
        let text = match empty {
            true => "Nothing waits for you, and nothing is on the list.",
            false => "Nothing waits for you.",
        };
        self.push(Line::styled(format!("   {text}"), grey()), None);
        if !empty {
            return;
        }
        self.gap();
        let text = format!(
            "Type below what you want for {}, one thing or ten: a wish, something that is \
             broken, a half idea, a question. The assistant sorts them, and here you see how \
             far each one is.",
            self.read.title()
        );
        for l in wrap(&text, self.width.saturating_sub(5).min(90)) {
            self.push(format!("   {l}"), None);
        }
    }

    /// A request at a step of theirs, with more to come after it: a question like any other.
    fn step_of_theirs(&mut self, n: u64) {
        if self.page.open == Some(Open::Request(n)) {
            return self.opened(n);
        }
        let spot = Spot::Request(n);
        let (l, s) = (&self.read.whole, self.stood(n));
        let r = &l.requests[&n];
        if self.only_stays(n) {
            // Something else asks about it by now.
            let mut left = self.sign(&spot, " ", grey());
            left.push(Span::styled(plain(&r.title), grey()));
            self.push(Line::from(fit(left, self.width)), Some(spot));
            return self.missing(n);
        }
        if self.page.is_settled(n) {
            let (says, _) = self.says_of(n, r, &s);
            let mut left = match self.page.words.fine.contains_key(&n) {
                true => self.sign(&spot, "✓", green()),
                false => self.sign(&spot, " ", grey()),
            };
            left.push(Span::styled(plain(&r.title), grey()));
            if width(&left) + 3 + width(&says) <= self.width {
                left.push(Span::raw("   "));
                return self.push([left, says].concat(), Some(spot));
            }
            self.push(Line::from(fit(left, self.width)), Some(spot.clone()));
            let says = [vec![Span::raw("   ")], says].concat();
            return self.push(Line::from(fit(says, self.width)), Some(spot));
        }
        let right = self.who("the assistant", s.live.as_ref().and_then(|l| l.since));
        let mut left = self.sign(&spot, "?", amber());
        let asks = ": fine to go on?";
        let room = self
            .width
            .saturating_sub(width(&left) + asks.width() + width(&right) + 2);
        let asks = format!("{}{asks}", cut(&plain(&r.title), room));
        left.push(Span::styled(asks, self.style(&spot, Style::new())));
        let (part, then) = match press::offer(self.read, n, &s) {
            Some(o) => (o.part, o.then),
            None => (None, press::next(self.read, n)),
        };
        let part = part.map(|p| format!("its part {p}"));
        // First where they look: that is what they need before they can say anything.
        let live = Some(self.is_live(n, r, &s)).filter(|t| !t.is_empty());
        let more = part.into_iter().chain(live);
        let more: Vec<String> = more.chain(then.map(|t| format!("then: {t}"))).collect();
        let more = more.join(" · ");
        let fits = width(&left) + 3 + more.width() + 2 + width(&right) <= self.width;
        if fits && !more.is_empty() {
            left.push(Span::styled(format!("   {more}"), grey()));
        }
        self.push(ends(left, right, self.width), Some(spot.clone()));
        if !fits {
            self.text(&more, 3, grey(), Some(spot));
        }
        self.missing(n);
    }

    /// What only their yes is missing for.
    fn finished(&mut self, its: &[u64]) {
        if self.height >= LOW {
            self.gap();
        }
        let over = |n: &u64| self.page.is_settled(*n) || self.only_stays(*n);
        let left = its.iter().filter(|n| !over(n));
        let (sign, name, number) = match left.count() {
            0 => (green(), "Finished", String::new()),
            n => (amber(), "Finished: fine to close?", format!("  {n}")),
        };
        let line = vec![
            Span::raw(" "),
            Span::styled("✓", sign),
            Span::raw(" "),
            Span::styled(name, group_name()),
            Span::styled(number, grey()),
        ];
        self.heading(Line::from(line));
        self.requests(its);
    }
}

/// How much there is of what the top row counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    pub answer: usize,
    pub close: usize,
    pub stuck: usize,
    pub working: usize,
    pub waiting: usize,
    pub queued: usize,
}

impl Counted {
    /// The columns of all of it in the longest words.
    fn long(&self) -> usize {
        let all = [
            (self.answer, "to answer"),
            (self.close, "to close"),
            (self.stuck, "stuck"),
            (self.working, "being worked on"),
            (self.waiting, "waiting"),
            (self.queued, "queued"),
        ];
        let its = all.iter().filter(|(n, _)| *n > 0);
        let its: Vec<usize> = its.map(|(n, what)| format!("{n} {what}").width()).collect();
        // Between what is theirs to do and the rest is more room.
        let apart = self.answer + self.close > 0;
        its.iter().sum::<usize>() + 3 * its.len().saturating_sub(1) + 2 * usize::from(apart)
    }
}

impl Builder<'_> {
    /// What the page shows of each, in the words of its groups: counted from its own rows, so that the
    /// two never disagree.
    pub(super) fn all_counts(&self) -> Counted {
        let fine = |n: &u64| self.page.is_settled(*n) || self.only_stays(*n);
        let its = || self.groups.iter().filter(|(n, _)| !fine(n));
        let of = |s: State| its().filter(|(_, x)| *x == s).count();
        // What can't be answered before its machine is back isn't asked of them now.
        let away = |k: &super::Key| matches!(self.app.shut_now(k), Some(super::Shut::Offline(_)));
        let waits = |k: &super::Key| self.app.waits(k) && !away(k);
        let rows = self.page.rows.iter().filter(|r| waits(&r.key)).count();
        let changes = self.page.changes.iter();
        let changes = changes.filter(|n| waits(&super::Key::Change(**n))).count();
        let coming = self.read.whole.decisions.values();
        let coming = coming.filter(|d| d.waits(self.at)).count();
        Counted {
            answer: rows + changes + coming + of(State::Pass),
            close: of(State::Close),
            stuck: of(State::Stuck),
            working: of(State::Working),
            waiting: of(State::Waiting),
            queued: of(State::Queued),
        }
    }
}

/// The top row: the project, what needs them, and how much there is of everything.
pub fn head(page: &super::Page, read: &data::Read, c: Counted, columns: usize) -> Line<'static> {
    let title = read.title();
    let named = title.to_lowercase().contains("assistant");
    let mut name = vec![Span::styled(title, bold())];
    let of = Span::styled(" assistant", grey());
    if page.behind.is_some() {
        if !named {
            name.push(of);
        }
        name.push(Span::styled(" › ", grey()));
        name.push(Span::styled("its settings and sessions", bold()));
        return ends(name, Vec::new(), columns);
    }
    let long = columns >= 120;
    if !named && (long || width(&name) + of.width() + 2 + c.long() <= columns) {
        name.push(of);
    }
    if long {
        let is = match read.whole.about.running {
            crate::fleet::list::Running::On => "on",
            crate::fleet::list::Running::Paused => "paused",
            crate::fleet::list::Running::Off => "off",
            crate::fleet::list::Running::SettingUp => "being set up",
        };
        // The numbers matter more than the key's words.
        let need = 2 + c.long();
        let ways = [
            format!("   {is} · ctrl+x: its settings, pause"),
            format!("   {is} · ctrl+x: settings"),
            format!("   {is}"),
        ];
        let fits = |t: &String| width(&name) + t.width() + need <= columns;
        let way = ways.into_iter().find(fits).unwrap_or_default();
        name.push(Span::styled(way, grey()));
    }
    let red = Style::new().fg(super::RED);
    let theirs = amber().add_modifier(Modifier::BOLD);
    let working = if long { "being worked on" } else { "worked on" };
    let all = [
        (c.answer, "to answer", theirs),
        (c.close, "to close", theirs),
        (c.stuck, "stuck", red),
        (c.working, working, grey()),
        (c.waiting, "waiting", grey()),
        (c.queued, "queued", grey()),
    ];
    let mut right: Vec<Span<'static>> = Vec::new();
    for (i, (n, what, style)) in all.into_iter().enumerate() {
        if n == 0 {
            continue;
        }
        let text = format!("{n} {what}");
        // What is theirs to do stands apart from the rest.
        let dot = match (right.len(), i) {
            (0, _) => "",
            (_, 2..) if long && right.last().is_some_and(|s| s.style == theirs) => "  ·  ",
            _ => " · ",
        };
        if width(&name) + 2 + width(&right) + dot.width() + text.width() > columns {
            break;
        }
        if !dot.is_empty() {
            let style = if i == 1 { theirs } else { grey() };
            right.push(Span::styled(dot, style));
        }
        right.push(Span::styled(text, style));
    }
    ends(name, right, columns)
}
