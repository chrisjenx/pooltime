//! What happened without the owner since they were last here: what the assistant decided, what it says
//! to what they asked, and what is finished.

use std::borrow::Cow;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::super::app::App;
use super::super::super::model::{plain, work_group, Group as Work};
use super::super::super::news::cut;
use super::super::super::ui::grey;
use super::super::said::shown;
use super::super::{data, Fold, Key, Page, Spot};
use super::{bold, closed_by, ends, fit, width, Builder, Part, NARROW, WIDE};
use crate::fleet::list::closing::Closing;
use crate::fleet::list::levels::{Moved, Mover};
use crate::fleet::list::state::State;
use crate::fleet::list::{Message, Running, Source};

/// What the assistant said to something in the message `m` that asks for no work.
fn said_to(m: &Message) -> impl Iterator<Item = (String, String)> + '_ {
    let all = m.left_out.iter();
    all.map(|o| (plain(&o.quote), plain(o.why.trim())))
}

impl Builder<'_> {
    /// What they asked or answered in their own words, and the assistant answered since.
    fn answered_since(&self) -> Vec<u64> {
        let (l, since) = (&self.read.whole, self.page.since);
        let its = l.messages.iter().filter(|(_, m)| {
            let own = m.source == Source::Pressed && m.session.is_none();
            // Of an answer only what is new: before, nothing showed what was said to it.
            let new = match m.to.or(m.change) {
                None => m.seen_at.is_none(),
                Some(_) => m.seen_at.is_none() && m.sorted_at.is_some_and(|at| at > since),
            };
            own && new && m.sorted_at.is_some() && !m.left_out.is_empty()
        });
        its.map(|(n, _)| *n).collect()
    }

    /// The requests that are finished since then, the newest first: not those that only want their yes,
    /// nor what they closed themselves.
    pub(in super::super) fn finished_since(&self) -> Vec<u64> {
        let l = &self.read.whole;
        let its = self.groups.iter().filter(|(n, state)| {
            let r = &l.requests[n];
            let new = r.closed_at.is_some_and(|at| at > self.page.since);
            // Not what they closed themselves: that they know.
            let theirs = r.fine.as_ref().is_some_and(|f| f.closed(r));
            let over = new && !r.dropped && !theirs;
            over || (*state == State::Finished && r.closed_at.is_none())
        });
        let mut its: Vec<u64> = its.map(|(n, _)| *n).collect();
        its.sort_by_key(|n| super::work::newest(&self.stood(*n), &l.requests[n]));
        its
    }

    pub(super) fn since(&mut self) {
        self.part = Part::Since;
        let since = self.page.since;
        let answered = self.answered_since();
        let finished = self.finished_since();
        // One that stands among the questions says it there.
        let stands = |c: &Closing| {
            let mut rows = self.page.rows.iter();
            rows.any(|r| !self.app.waits(&r.key) && self.read.closed_in(r) == Some(c))
        };
        let closed = self.read.closed.iter().filter(|c| c.at > since);
        let closed: Vec<Closing> = closed.filter(|c| !stands(c)).cloned().collect();
        let decided = data::decided(self.read, since, None);
        // What they set themselves stands on the assistant's own page.
        let by_itself = |m: &&Moved| !matches!(m.by, Mover::Owner | Mover::Yes);
        let moves = self.read.whole.about.moves.iter();
        let moves: Vec<_> = moves.filter(|m| m.at > since).filter(by_itself).collect();
        if answered.is_empty()
            && finished.is_empty()
            && closed.is_empty()
            && decided.is_empty()
            && moves.is_empty()
        {
            return;
        }
        self.part_gap();
        let when = data::when(since, self.at, None);
        let name = match (self.width, when.contains(", ")) {
            // They were never here.
            _ if !self.page.was_here => format!("Since {when}"),
            (WIDE.., true) => format!("Since you were here {when}"),
            (_, true) => format!("Since you were here ({})", when.replace(", ", " ")),
            (_, false) if when.contains(':') => format!("Since you were here at {when}"),
            (_, false) => format!("Since you were here on {when}"),
        };
        self.band(&name, bold(), "");
        if !decided.is_empty() {
            let names: Vec<_> = decided.iter().map(|(_, d)| plain(&d.what)).collect();
            let at = decided.first().and_then(|(_, d)| d.gone_at);
            let (n, names) = (decided.len(), names.join(" · "));
            self.happened(Fold::Decided, "it decided without you", n, &names, at);
            if self.unfolded(Fold::Decided) {
                for (n, d) in &decided {
                    self.decision(*n, d);
                }
            }
        }
        if !finished.is_empty() {
            let of = |n: &u64| &self.read.whole.requests[n];
            let names: Vec<_> = finished.iter().map(|n| plain(&of(n).title)).collect();
            let first = finished[0];
            let at = of(&first).closed_at;
            let at = at.or(super::work::live_since(&self.stood(first)));
            let (n, names) = (finished.len(), names.join(" · "));
            self.happened(Fold::Finished, "finished", n, &names, at);
            if self.unfolded(Fold::Finished) {
                self.requests(&finished);
            }
        }
        for n in answered {
            self.answered(n);
        }
        for c in &closed {
            self.closing(c);
        }
        for m in moves {
            self.moved(m);
        }
    }

    /// Several things of one kind, in a line that unfolds.
    fn happened(&mut self, f: Fold, name: &str, n: usize, names: &str, at: Option<u64>) {
        let spot = Spot::Fold(f);
        let open = self.unfolded(f);
        self.begins();
        let mut left = self.sign(&spot, if open { "▾" } else { "▸" }, grey());
        left.push(Span::styled(
            name.to_owned(),
            self.style(&spot, Style::new()),
        ));
        left.push(Span::styled(format!("  {n}"), grey()));
        let right = match open || self.width < NARROW {
            true => Vec::new(),
            false => vec![Span::styled(data::ago(self.at, at), grey())],
        };
        if !open && self.width >= NARROW {
            let room = self
                .width
                .saturating_sub(width(&left) + 3 + width(&right) + 2);
            left.push(Span::styled(format!("   {}", cut(names, room)), grey()));
        }
        self.push(ends(left, right, self.width), Some(spot));
    }

    /// Something they wrote that asks for no work, with what the assistant says to it.
    pub(super) fn answered(&mut self, n: u64) {
        let spot = Spot::Message(n);
        let l = &self.read.whole;
        let m = &l.messages[&n];
        let whole = self.page.whole.contains(&n);
        let to = m.to.and_then(|q| l.questions.get(&q));
        let about = m.about.and_then(|r| l.requests.get(&r));
        let about = match (to, about) {
            (Some(q), _) => format!(" to “{}”", cut(&plain(&q.text), 30)),
            (None, Some(r)) => format!(" about {}", cut(&plain(&r.title), 30)),
            (None, None) => String::new(),
        };
        let mut all: Vec<(String, Option<String>)> =
            said_to(m).map(|(q, a)| (q, Some(a))).collect();
        if all.is_empty() {
            // Found by its words: it is work, or not sorted yet.
            all.push((plain(&shown(&m.text)), None));
        }
        for (i, (quote, answer)) in all.into_iter().enumerate() {
            let verb = match quote.contains('?') {
                true => "you asked",
                false => "you wrote",
            };
            let ago = match i {
                0 if self.width >= NARROW && answer.is_some() => data::ago(self.at, m.sorted_at),
                _ => String::new(),
            };
            let right = match ago.as_str() {
                "" => Vec::new(),
                "now" => vec![Span::styled("answered just now", grey())],
                ago => vec![Span::styled(format!("answered {ago}"), grey())],
            };
            let says = format!("{verb}{about}: ");
            let room = (self.width).saturating_sub(3 + says.width() + width(&right) + 4);
            let lead = match i {
                0 => self.lead(&spot, 1, 3),
                _ => Span::raw("   "),
            };
            let quote = format!("“{}”", cut(&quote, room));
            let white = Style::new().fg(Color::White);
            let left = vec![
                lead,
                Span::styled(says, grey()),
                Span::styled(quote, self.style(&spot, white)),
            ];
            self.push(ends(left, right, self.width), Some(spot.clone()));
            let Some(answer) = answer else {
                continue;
            };
            if whole {
                self.text(&answer, 5, white, Some(spot.clone()));
                continue;
            }
            let room = self.width.saturating_sub(7);
            let text = match answer.width() > room {
                true => format!("{} ▸", cut(&answer, room.saturating_sub(2))),
                false => answer,
            };
            let line = vec![Span::raw("     "), Span::styled(text, white)];
            self.push(Line::from(fit(line, self.width)), Some(spot.clone()));
        }
        if let Some(r) = self.out.last_mut() {
            r.seen = Some(n);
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

    /// An area in which the assistant asks more than it did, without that the owner set it.
    fn moved(&mut self, m: &Moved) {
        let l = &self.read.whole;
        let why = match m.by {
            Mover::Undone => {
                let d = m.decision.and_then(|n| l.decisions.get(&n));
                let what = d.map_or("a decision".into(), |d| format!("“{}”", plain(&d.what)));
                format!("you undid {what}")
            }
            Mover::Against => "you chose against its pick".into(),
            _ => plain(&m.why),
        };
        let text = format!("   {}: it is at “{}” again", m.area.name(), m.to.name());
        let left = vec![
            Span::styled(text, Style::new()),
            Span::styled(format!("   {why}"), grey()),
        ];
        let ago = Span::styled(data::ago(self.at, Some(m.at)), grey());
        self.push(ends(left, vec![ago], self.width), None);
    }
}

/// What they sent and the assistant hasn't sorted yet: a line over the field, until it is work or is
/// answered.
pub fn tray(app: &App, page: &Page, columns: usize, at: u64) -> Option<Line<'static>> {
    let read = page.read.as_ref().filter(|_| page.behind.is_none())?;
    let its = read.whole.messages.values().filter(|m| {
        let own = m.source == Source::Pressed && m.session.is_none();
        // An answer in their own words stands on its question's row as long as there is one.
        let here = match m.to {
            None => m.about.is_none() && m.change.is_none(),
            Some(q) => {
                let row = page.rows.iter().any(|r| r.key == Key::Asked(q));
                !row && read.whole.questions.get(&q).is_some_and(|q| q.taken())
            }
        };
        own && m.sorted_at.is_none() && here
    });
    let said = page.words.said.iter().filter(|s| s.about.is_none());
    let mut all: Vec<(Cow<str>, Option<u64>)> = its.map(|m| (shown(&m.text), Some(m.at))).collect();
    all.extend(said.map(|s| (s.text.as_str().into(), None)));
    let (text, sent) = all.last()?;
    let (ago, then) = match sent {
        None => (String::new(), "on its way".into()),
        Some(sent) => (data::ago(at, Some(*sent)), becomes(app, read)),
    };
    let ago = match ago.as_str() {
        ago if ago.ends_with("m ago") || ago.ends_with("h ago") || ago.ends_with("d ago") => ago,
        _ => "just now",
    };
    let first = match all.len() {
        1 => format!("sent {ago}: "),
        n => format!("sent {n}, the last {ago}: "),
    };
    let then = match columns {
        WIDE.. => format!("   {then}"),
        NARROW.. => format!("   {}", then.split(':').next().unwrap_or_default()),
        _ => String::new(),
    };
    let room = columns.saturating_sub(1 + first.width() + then.width() + 3);
    // The words matter more than what is said of them.
    let (room, then) = match room < 24 {
        true => (columns.saturating_sub(4 + first.width()), String::new()),
        false => (room, then),
    };
    let line = vec![
        Span::styled(format!(" {first}"), grey()),
        Span::styled(
            format!("“{}”", cut(&plain(text), room)),
            Style::new().fg(Color::White),
        ),
        Span::styled(then, grey()),
    ];
    Some(Line::from(fit(line, columns)))
}

/// What becomes of words that the assistant hasn't sorted: never more than is so.
fn becomes(app: &App, read: &data::Read) -> String {
    match read.whole.about.running {
        Running::Paused => return "kept until the assistant goes on".into(),
        Running::Off => return "kept: the assistant is turned off".into(),
        Running::SettingUp | Running::On => {}
    }
    match data::assistant(app, read) {
        None => "kept until the assistant is there".into(),
        Some(s) if s.offline_since.is_some() => format!("waits for {}", plain(&s.machine)),
        Some(s) if work_group(&s.info) == Work::Working => "being sorted".into(),
        Some(_) => "it becomes work, or is answered under Since you were here".into(),
    }
}
