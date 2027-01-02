//! Every open request once, under what happens with it: stuck, being worked on, waiting, queued. Also the
//! row of one in any other part of the page, and all that stands in an opened one.

use std::cmp::Reverse;
use std::time::Duration;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::super::app::within;
use super::super::super::model::{age, plain, summary, wrap};
use super::super::super::news::cut;
use super::super::super::ui::{grey, GREEN, RED};
use super::super::links;
use super::super::said::shown;
use super::super::{data, press, Fold, Open, Spot};
use super::decides::fill;
use super::{
    bold, ends, fit, green, group_name, link_of, on_day, width, Builder, Part, LOW, NARROW, SMALL,
    WIDE,
};
use crate::fleet::list::state::{Parts, State, Stood, Stuck, Why};
use crate::fleet::list::{By, Group, Request, Source};

/// The columns before what an opened request says: what it is, in a word or two.
const LABEL: usize = 13;
const INSIDE: usize = 5;
/// In the line for what a finished request lacks.
const LACKS: &str = "what is missing?";
/// How long after the last key no request changes its place under the cursor.
const STEADY: Duration = Duration::from_secs(20);

type Spans = Vec<Span<'static>>;

/// `3 of 5 parts done`
fn parts_done(p: Option<Parts>) -> Option<String> {
    p.map(|p| format!("{} of {} parts done", p.done, p.of))
}

impl Builder<'_> {
    /// The columns of a request's title, of its session and of when that was last active.
    pub(super) fn columns(&self) -> (usize, usize, usize) {
        match self.width {
            // What is wider than the pictures shows more of the titles.
            w @ 130.. => (34 + (w.saturating_sub(140) / 4).min(26), 14, 11),
            110.. => (31, 13, 10),
            _ => (26, 10, 8),
        }
    }

    pub(super) fn stood(&self, n: u64) -> Stood {
        self.states.get(&n).cloned().unwrap_or_default()
    }

    /// Whether something that waits for the owner about a request has a row above: then the request has
    /// none of its own.
    fn stands_above(&self, asks: &[String]) -> bool {
        // How a session waits can be known here before or after the server says it.
        let of = |key: &str| key.split(':').nth(1).map(str::to_owned);
        let changes = self.page.changes.iter().map(|n| super::Key::Change(*n));
        let rows = self.page.rows.iter().map(|r| r.key.clone());
        let rows: Vec<String> = rows.chain(changes).map(|k| data::called(&k)).collect();
        let soon = |k: &String| {
            let n = k.strip_prefix('D').and_then(|n| n.parse().ok());
            n.and_then(|n: u64| self.read.whole.decisions.get(&n))
                .is_some_and(|d| d.waits(self.at))
        };
        asks.iter().any(|k| {
            let its = of(k);
            soon(k) || (rows.iter()).any(|r| r == k || (its.is_some() && of(r) == its))
        })
    }

    /// The requests that are no part of another, each with its state, in the order of their rows. While the
    /// cursor moves among them, those of the work stay where they were.
    pub(super) fn groups(&self) -> Vec<(u64, State)> {
        let l = &self.read.whole;
        let top = l.requests.iter().filter(|(_, r)| r.parent.is_none());
        let mut now: Vec<(u64, State, _)> = top
            .map(|(n, r)| {
                let s = self.stood(*n);
                let state = match s.state.unwrap_or(State::Unknown) {
                    // Nothing on the page asks it, such as where its machine is away.
                    State::Answer if !self.stands_above(&s.asks) => State::Waiting,
                    State::Unknown => State::Waiting,
                    state => state,
                };
                // What they said to be fine stays where it was for a moment.
                let fine = self.page.words.fine.get(n);
                let state = match (fine, self.page.stays_in(*n)) {
                    (Some(f), _) => f.state,
                    // What they write is still about it as it was.
                    (None, Some(was)) if !self.waits_for_yes(*n) => was,
                    _ => state,
                };
                let live = fine.map_or_else(|| live_since(&s), |f| f.since);
                let last = u64::MAX;
                let order = match state {
                    State::Stuck => s.stuck.as_ref().and_then(|s| s.at).unwrap_or(last),
                    State::Waiting => s.look.unwrap_or(last),
                    State::Close | State::Finished => last - live.unwrap_or(0),
                    State::Closed => last - r.closed_at.unwrap_or(0),
                    _ => 0,
                };
                (*n, state, (r.own.is_some(), order, r.asked_at, *n))
            })
            .collect();
        now.sort_by_key(|(_, _, order)| *order);
        let now: Vec<(u64, State)> = now.into_iter().map(|(n, s, _)| (n, s)).collect();
        let among = match &self.page.at {
            Spot::Request(_)
            | Spot::Tell(_)
            | Spot::On(..)
            | Spot::Link(..)
            | Spot::Drop(_)
            | Spot::DropYes(_)
            | Spot::DropNo(_)
            | Spot::Fine(_)
            | Spot::Missing(_) => true,
            Spot::Fold(f) => matches!(f, Fold::Queued | Fold::Finished),
            _ => false,
        };
        let mut pinned = self.page.pinned.borrow_mut();
        // For as long as they are at it: a page that is only open shows what is so.
        if !among || !within(self.page.keyed, self.now, STEADY) {
            *pinned = None;
            return now;
        }
        // Only within the work. What begins to need them, or is over, goes there at once: else it stood
        // in two places, or in none.
        let stays = |s: &State| {
            use State::{Queued, Stuck, Waiting, Working};
            matches!(s, Stuck | Working | Waiting | Queued)
        };
        let was = pinned.take().unwrap_or_else(|| now.clone());
        let is = |n: u64| now.iter().find(|(m, _)| *m == n).map(|(_, s)| *s);
        let mut all: Vec<(u64, State)> = (was.into_iter())
            .filter(|(n, s)| stays(s) && is(*n).is_some_and(|s| stays(&s)))
            .collect();
        let new = now.iter().filter(|(n, _)| !all.iter().any(|(m, _)| m == n));
        let new: Vec<_> = new.copied().collect();
        all.extend(new);
        *pinned = Some(all.clone());
        all
    }

    fn waits_for_yes(&self, n: u64) -> bool {
        matches!(self.stood(n).state, Some(State::Close | State::Pass))
    }

    /// Whether request `n` stands where it was only for what they write there.
    pub(in super::super) fn only_stays(&self, n: u64) -> bool {
        self.page.stays_in(n).is_some() && !self.waits_for_yes(n)
    }

    pub(in super::super) fn at_state(&self, state: State) -> Vec<u64> {
        let all = self.groups.iter().filter(|(_, s)| *s == state);
        all.map(|(n, _)| *n).collect()
    }

    pub(super) fn work(&mut self) {
        self.part = Part::Work;
        let [stuck, working, waiting, queued] =
            [State::Stuck, State::Working, State::Waiting, State::Queued].map(|s| self.at_state(s));
        // One that is over stands on the page only while it is open, as from `ctrl+f`.
        let over = match self.page.open {
            Some(Open::Request(n))
                if !self.out.iter().any(|r| r.spot == Some(Spot::Request(n))) =>
            {
                let all = [&stuck, &working, &waiting, &queued];
                Some(n).filter(|n| !all.iter().any(|its| its.contains(n)))
            }
            _ => None,
        };
        let over = over.filter(|n| self.read.whole.requests.contains_key(n));
        let some = [&stuck, &working, &waiting, &queued];
        if some.iter().all(|its| its.is_empty()) && over.is_none() {
            return;
        }
        self.part_gap();
        self.band("Work", bold(), "");
        let wide = self.width >= WIDE;
        if !stuck.is_empty() {
            let more = match wide {
                true => "the assistant has to get these going again",
                false => "the assistant's to get going",
            };
            let right = if self.tells_stuck() {
                "it was told"
            } else {
                ""
            };
            let red = Style::new().fg(RED);
            self.state(("!", red), "stuck", stuck.len(), more, right);
            self.requests(&stuck);
        }
        if !working.is_empty() {
            let right = match self.width {
                WIDE.. => "session · last active · what it says",
                NARROW.. => "session · last active",
                _ => "last active",
            };
            let sign = ("●", green());
            self.state(sign, "being worked on", working.len(), "", right);
            self.requests(&working);
        }
        if !waiting.is_empty() {
            let right = match self.width {
                NARROW.. => "for what · next look",
                _ => "next look",
            };
            self.state(("◷", grey()), "waiting", waiting.len(), "", right);
            self.requests(&waiting);
        }
        if !queued.is_empty() {
            self.queued(&queued);
        }
        if let Some(n) = over {
            self.begins();
            self.opened(n);
        }
    }

    /// Whether the last column says when the assistant was told of what is stuck.
    fn tells_stuck(&self) -> bool {
        self.width >= WIDE && data::stands_by_server(self.read)
    }

    /// The row over the requests of one state.
    fn state(
        &mut self,
        (sign, style): (&'static str, Style),
        name: &str,
        n: usize,
        more: &str,
        right: &str,
    ) {
        let mut left = vec![
            Span::raw(" "),
            Span::styled(sign, style),
            Span::raw(" "),
            Span::styled(name.to_owned(), group_name()),
            Span::styled(format!("  {n}"), grey()),
        ];
        if !more.is_empty() && self.width >= NARROW {
            left.push(Span::styled(format!("   {more}"), grey()));
        }
        let right = match right.is_empty() {
            true => Vec::new(),
            false => vec![Span::styled(right.to_owned(), grey())],
        };
        self.heading(ends(left, right, self.width));
    }

    /// What nobody has begun: in a line, which unfolds.
    fn queued(&mut self, its: &[u64]) {
        let spot = Spot::Fold(Fold::Queued);
        let open = self.unfolded(Fold::Queued);
        self.begins();
        let mut line = self.sign(&spot, if open { "▾" } else { "▸" }, grey());
        line.push(Span::styled("queued", self.style(&spot, group_name())));
        line.push(Span::styled(format!("  {}", its.len()), grey()));
        let found = |n: &&u64| self.read.whole.requests[n].own.is_some();
        let found = its.iter().filter(found).count();
        let more = match (open, self.width) {
            (true, NARROW..) if found > 0 => {
                format!("   {found} of them the assistant came across by itself")
            }
            (true, _) | (_, 0..NARROW) => String::new(),
            (false, 110..) => {
                let first = self.names(its, 2);
                format!("   nobody has begun these · next: {first}")
            }
            (false, _) => format!("   not begun · next: {}", self.names(its, 1)),
        };
        line.push(Span::styled(more, grey()));
        self.push(Line::from(fit(line, self.width)), Some(spot));
        if open {
            self.requests(its);
        }
    }

    /// The titles of the first `most` of `its`, and `…` for the rest.
    fn names(&self, its: &[u64], most: usize) -> String {
        let all = its.iter().take(most);
        let all = all.map(|n| cut(&plain(&self.read.whole.requests[n].title), 40));
        let mut all: Vec<String> = all.collect();
        if its.len() > most && most > 1 {
            all.push("…".into());
        }
        all.join(", ")
    }

    pub(super) fn requests(&mut self, its: &[u64]) {
        for n in its {
            match &self.page.open {
                Some(Open::Request(o)) if o == n => self.opened(*n),
                _ => self.request(*n),
            }
        }
    }

    /// The row of request `n`: its title, and what is so of it.
    pub(super) fn request(&mut self, n: u64) {
        let spot = Spot::Request(n);
        let r = &self.read.whole.requests[&n];
        let s = self.stood(n);
        let title = plain(&r.title);
        let fine = self.page.words.fine.contains_key(&n);
        let style = match fine {
            true => grey(),
            false => self.style(&spot, Style::new()),
        };
        let lead = self.lead(&spot, 1, 3);
        let (says, right) = self.says_of(n, r, &s);
        if self.width < NARROW {
            let left = vec![lead, Span::styled(title, style)];
            self.push(ends(left, right, self.width), Some(spot.clone()));
            if fine || matches!(s.state, Some(State::Stuck | State::Close)) {
                // That is what they look for here.
                let text: String = says.iter().map(|s| s.content.as_ref()).collect();
                self.text(&text, 5, grey(), Some(spot));
            }
            return self.missing(n);
        }
        let (t, ..) = self.columns();
        let left = vec![lead, Span::styled(cut(&title, t), style)];
        let left = [fill(left, 3 + t + 1), says].concat();
        self.push(ends(left, right, self.width), Some(spot));
        self.missing(n);
    }

    /// The line under the row of a finished request in which they say what it lacks.
    pub(super) fn missing(&mut self, n: u64) {
        if self.page.missing != Some(n) {
            return;
        }
        let spot = Spot::Tell(n);
        let style = self.style(&spot, Style::new());
        let lead = vec![self.lead(&spot, 3, 5), Span::styled("✎ ", style)];
        let typed = self.page.words.tell.get(&n);
        self.typed(lead, typed, LACKS, style, spot);
    }

    /// What a request's row says after its title, and at its end.
    pub(super) fn says_of(&self, n: u64, r: &Request, s: &Stood) -> (Spans, Spans) {
        let (wide, narrow) = (self.width >= WIDE, self.width < NARROW);
        let small = |text: String| vec![Span::styled(text, grey())];
        let white = |text: String| vec![Span::raw(text)];
        if let Some(f) = self.page.words.fine.get(&n) {
            let (done, rest) = f.says(self.now);
            let says = vec![Span::styled(done, green()), Span::styled(rest, grey())];
            return (says, Vec::new());
        }
        let its = |s: &&super::super::Said| s.about == Some(n) && s.missing;
        if let Some(s) = self.page.words.said.iter().find(its) {
            let text = format!("you wrote: “{}”   on its way", plain(s.text.trim()));
            return (small(text), Vec::new());
        }
        match s.state.unwrap_or(State::Unknown) {
            State::Stuck => {
                let told = s.stuck.as_ref().and_then(|s| s.told_at);
                let right = match told {
                    _ if !self.tells_stuck() => String::new(),
                    Some(at) => data::ago(self.at, Some(at)),
                    None => "not yet".into(),
                };
                (white(self.why_stuck(s)), small(right))
            }
            State::Working => {
                let (_, who, last) = self.columns();
                let (name, now, at) = self.at_it(s);
                let active = match now {
                    true => Span::styled("now", Style::new().fg(GREEN)),
                    false => Span::styled(data::ago(self.at, at), grey()),
                };
                if narrow {
                    return (Vec::new(), vec![active]);
                }
                let left = small(cut(&name, who - 1));
                let left = [fill(left, who), vec![active]].concat();
                let mut left = fill(left, who + last + 1);
                let parts = [Some(self.doing(r, s)), parts_done(s.parts)];
                let parts = parts.into_iter().flatten().filter(|t| !t.is_empty());
                left.extend(small(parts.collect::<Vec<_>>().join(" · ")));
                (left, Vec::new())
            }
            State::Waiting | State::Answer | State::Unknown => {
                let look = s.look.or(r.next.as_ref().map(|n| n.look));
                let right = look.map_or(String::new(), |at| data::ahead(at, self.at, !wide, None));
                let left = match (&s.waits_for, &r.next) {
                    _ if s.state == Some(State::Answer) => {
                        [small("for ".into()), white("your answer".into())].concat()
                    }
                    (Some(what), _) => [small("for ".into()), white(plain(what))].concat(),
                    // Nobody said what for: what comes next is all there is.
                    (None, Some(next)) => small(plain(&next.what)),
                    (None, None) => small(plain(&r.line)),
                };
                (left, small(right))
            }
            State::Queued => {
                let text = match r.own {
                    Some(_) => "the assistant came across it",
                    None => "",
                };
                (small(text.into()), self.who("", Some(r.asked_at)))
            }
            State::Pass | State::Close | State::Finished | State::Closed => {
                (small(self.is_live(n, r, s)), Vec::new())
            }
        }
    }

    /// Who works on a request, whether right now, and when last.
    fn at_it(&self, s: &Stood) -> (String, bool, Option<u64>) {
        let Some(who) = &s.who else {
            return (String::new(), false, None);
        };
        // What this computer hears of a session is newer than when the list was read.
        match data::session(self.app, &who.id) {
            Some(x) => {
                let (now, at) = data::lively(x);
                (self.read.short(&x.info.name), now, at)
            }
            None => {
                let now = who.active_at.is_none();
                (self.read.short(&who.name), now, who.active_at)
            }
        }
    }

    /// What the session that works on `r` says it does.
    fn doing(&self, r: &Request, s: &Stood) -> String {
        let who = s.who.as_ref();
        let its = who.and_then(|w| data::session(self.app, &w.id));
        let detail = its.and_then(|x| x.info.detail.as_deref()).map(plain);
        let detail = detail.or_else(|| who.and_then(|w| w.says.as_deref()).map(plain));
        let detail = detail.filter(|d| !d.is_empty());
        let line = Some(plain(&r.line)).filter(|l| !l.is_empty());
        let all = detail.or(line);
        all.or_else(|| its.map(|x| plain(&summary(x))))
            .unwrap_or_default()
    }

    fn why_stuck(&self, s: &Stood) -> String {
        let Some(Stuck { why, at, .. }) = &s.stuck else {
            return "nothing moves it".into();
        };
        let name = s.who.as_ref().map(|w| self.read.short(&w.name));
        let its = match &name {
            Some(n) if !n.is_empty() => format!("its session {n}"),
            _ => "its session".into(),
        };
        // What it waited for is forgotten: nobody knows since when.
        let long = age(self.at, at.filter(|at| *at > 0));
        let with = |before: &str, after: &str| match long.is_empty() {
            true => String::new(),
            false => format!("{before}{long}{after}"),
        };
        match why {
            Why::Nobody => "nobody is on it".into(),
            Why::Ended => format!("nobody is on it: its session ended{}", with(" ", " ago")),
            Why::Failed => format!("nobody is on it: its session failed{}", with(" ", " ago")),
            Why::Gone => "nobody is on it: its session is gone".into(),
            Why::Idle => match long.is_empty() {
                true => format!("{its} does nothing"),
                false => format!("{its} did nothing for {long}"),
            },
            Why::Offline => format!("the machine of {its} is offline{}", with(" for ", "")),
            Why::Overdue => format!("it was due{}, and nobody took it up", with(" ", " ago")),
            Why::Ask => "it is at a step of yours, and nobody asked you".into(),
            Why::Unknown => "nothing moves it".into(),
        }
    }

    /// Since when what was done is there, and where: `live since yesterday 18:10 · release 2.4`.
    pub(super) fn is_live(&self, n: u64, r: &Request, s: &Stood) -> String {
        if r.dropped {
            let note = r.note.as_deref().map(plain).unwrap_or_default();
            return match note.is_empty() {
                true => "dropped".into(),
                false => format!("dropped: {note}"),
            };
        }
        let live = s.live.as_ref();
        let since = live.and_then(|l| l.since).or(r.closed_at);
        let since = since.map(|at| {
            let stages = self.read.whole.stages_of(n).into_iter();
            let done = stages.filter(|x| !matches!(x.group, Group::Yours | Group::Waiting));
            let step = done.rev().find(|x| r.passed.contains_key(&x.name));
            let step = step.map_or("done".into(), |x| plain(&x.name));
            // The time of day tells something only of yesterday and today.
            let when = match data::day(at, self.at, None).as_str() {
                "today" => data::clock(at, None),
                "yesterday" => format!("yesterday {}", data::clock(at, None)),
                day => day.to_owned(),
            };
            format!("{step} since {when}")
        });
        let note = || r.note.as_deref().map(plain);
        let proof = live
            .and_then(|l| l.proof.as_deref())
            .map(plain)
            .or_else(note);
        let all = since.into_iter().chain(proof.filter(|p| !p.is_empty()));
        all.collect::<Vec<_>>().join(" · ")
    }

    // An opened request.

    /// A line of an opened request: what it is, and what is said of it, on as many rows as that needs.
    fn inside(&mut self, label: &str, text: Spans, head: &Spot) {
        let narrow = self.width < NARROW;
        let indent = if narrow { INSIDE } else { INSIDE + LABEL };
        let room = self.width.saturating_sub(indent + 1).max(8);
        let mut rows: Vec<Spans> = vec![Vec::new()];
        let source: String = text.iter().map(|s| s.content.as_ref()).collect();
        for s in text {
            // A piece goes on where the one before it ended, and breaks between words.
            for word in s.content.split_inclusive(' ') {
                let used = width(rows.last().expect("one at least"));
                if used > 0 && used + word.trim_end().width() > room {
                    rows.push(Vec::new());
                }
                let word = if width(rows.last().expect("one at least")) == 0 {
                    word.trim_start()
                } else {
                    word
                };
                for piece in wrap(word.trim_end(), room) {
                    let row = rows.last_mut().expect("one at least");
                    let full = !row.is_empty() && width(row) + piece.width() > room;
                    if full {
                        rows.push(Vec::new());
                    }
                    let row = rows.last_mut().expect("one at least");
                    row.push(Span::styled(piece, s.style));
                }
                let blanks = word.len() - word.trim_end().len();
                let row = rows.last_mut().expect("one at least");
                row.push(Span::styled(" ".repeat(blanks), s.style));
            }
        }
        links::carry(&mut rows, &source, &self.files().text(&source));
        for (i, row) in rows.into_iter().enumerate() {
            let lead = match i {
                0 if !narrow => format!("{}{label:<LABEL$}", " ".repeat(INSIDE)),
                _ => " ".repeat(indent),
            };
            if i == 0 && narrow {
                let label = Line::styled(format!("{}{label}", " ".repeat(INSIDE - 2)), grey());
                self.push(label, Some(head.clone()));
            }
            let line = [vec![Span::styled(lead, grey())], row].concat();
            self.push(line, Some(head.clone()));
        }
    }

    /// The open request: their words, how far it is, who is on it, and what can be done.
    pub(super) fn opened(&mut self, n: u64) {
        let head = Spot::Request(n);
        // What is said here names the files of the session on it, else the assistant's.
        let on = data::on(self.app, self.read, Some(n)).map(|s| s.info.session_id.clone());
        self.files = on.or_else(|| self.read.whole.about.assistant.clone());
        let l = &self.read.whole;
        let r = &l.requests[&n];
        let s = self.stood(n);
        let mut left = self.sign(&head, "▾", grey());
        left.push(Span::styled(plain(&r.title), bold()));
        self.push(Line::from(fit(left, self.width)), Some(head.clone()));
        let small = |t: String| Span::styled(t, grey());
        let white = |t: String| Span::styled(t, Style::new().fg(Color::White));

        match &r.own {
            None => {
                let from = r.from.and_then(|m| l.messages.get(&m));
                let label = match from.map(|m| m.source) {
                    Some(Source::Imported) => "In the list",
                    _ => "You asked",
                };
                let day = data::day(r.asked_at, self.at, None);
                let words = white(format!("“{}”", plain(r.words.trim())));
                self.inside(label, vec![words, small(format!("   {day}"))], &head);
            }
            Some(why) => self.inside("It found", vec![white(plain(why.trim()))], &head),
        }
        self.how_far(n, &head);
        self.parts(n, &head);
        self.is_so(n, r, &s, &head);
        for (_, q) in l.asked_about(n) {
            if let Some(a) = l.answered(q) {
                let day = data::day(q.answer.as_ref().map_or(0, |a| a.at), self.at, None);
                let label = if q.imported() {
                    "In the list"
                } else {
                    "You chose"
                };
                let all = vec![
                    white(plain(&a)),
                    small(format!(" to “{}”   {day}", plain(&q.text))),
                ];
                self.inside(label, all, &head);
            }
        }
        let about = |m: &&crate::fleet::list::Message| m.about == Some(n) && m.session.is_none();
        for m in l.messages.values().filter(about) {
            // A server of before doesn't say when one was read.
            let read =
                m.read_at.is_some() || m.sorted_at.is_some() || !data::stands_by_server(self.read);
            let state = match read {
                true => String::new(),
                false => "   not read by the assistant yet".into(),
            };
            let words = white(format!("“{}”", plain(shown(&m.text).trim())));
            self.inside("You wrote", vec![words, small(state)], &head);
            for o in &m.left_out {
                let why = plain(o.why.trim());
                self.inside("It answered", vec![Span::raw(why)], &head);
            }
        }
        for s in self.page.words.said.iter().filter(|s| s.about == Some(n)) {
            let words = white(format!("“{}”", plain(s.text.trim())));
            let state = small("   on its way".into());
            self.inside("You wrote", vec![words, state], &head);
        }
        let other = r.different.as_deref().map(plain);
        if let Some(d) = other.filter(|d| !d.eq_ignore_ascii_case("nothing")) {
            self.inside("Not as asked", vec![Span::raw(d)], &head);
        }
        if self.height >= LOW {
            self.gap();
        }
        self.files = None;
        self.deeds(n);
        if self.height >= SMALL {
            self.gap();
        }
    }

    /// What is so of an open request now: who is on it, why it is stuck, what it waits for.
    fn is_so(&mut self, n: u64, r: &Request, s: &Stood, head: &Spot) {
        let small = |t: String| Span::styled(t, grey());
        match s.state.unwrap_or(State::Unknown) {
            State::Working => {
                let (name, now, at) = self.at_it(s);
                let active = match now {
                    true => Span::styled("now", Style::new().fg(GREEN)),
                    false => small(data::ago(self.at, at)),
                };
                let mut all = vec![
                    Span::raw(format!("the session {name}")),
                    small(", last active ".into()),
                    active,
                ];
                let doing = self.doing(r, s);
                if !doing.is_empty() {
                    all.extend([small(": ".into()), Span::raw(doing)]);
                }
                self.inside("Who", all, head);
            }
            State::Stuck => {
                let why = self.why_stuck(s);
                self.inside("Stuck", vec![Span::raw(why)], head);
            }
            State::Close | State::Pass | State::Finished | State::Closed => {
                let label = if r.dropped { "Dropped" } else { "Done" };
                let text = self.is_live(n, r, s);
                let note = r.note.as_deref().map(plain);
                let note = note.filter(|t| !r.dropped && !text.contains(t.as_str()));
                let note = note.map(|t| small(format!("   {t}")));
                let all = [Some(Span::raw(text)), note].into_iter().flatten();
                return self.inside(label, all.collect(), head);
            }
            State::Waiting | State::Answer => {
                if let Some(what) = &s.waits_for {
                    self.inside("Waits for", vec![Span::raw(plain(what))], head);
                }
            }
            State::Queued | State::Unknown => {}
        }
        let doing = s.state == Some(State::Working);
        if !r.line.is_empty() && !(doing && self.doing(r, s) == plain(&r.line)) {
            let ago = data::ago(self.at, r.line_at);
            let all = vec![Span::raw(plain(&r.line)), small(format!("   {ago}"))];
            self.inside("It says", all, head);
        }
        if let Some(next) = &r.next {
            let when = match next.look <= self.at {
                true => format!("was due {}", data::ago(self.at, Some(next.look))),
                false => {
                    let when = data::ahead(next.look, self.at, false, None);
                    format!("looked at again {when}")
                }
            };
            let all = vec![Span::raw(plain(&next.what)), small(format!("   {when}"))];
            self.inside("Then", all, head);
        }
    }

    /// The steps: what passed and by whom, where it stands, what is left.
    fn how_far(&mut self, n: u64, head: &Spot) {
        let l = &self.read.whole;
        let r = &l.requests[&n];
        let stages = l.stages_of(n);
        let at = l.stage(n).map(|s| &s.name);
        let here = at.and_then(|a| stages.iter().position(|s| s.name == *a));
        let here = here.filter(|_| r.closed_at.is_none());
        let small = |t: String| Span::styled(t, grey());
        let mut all: Spans = Vec::new();
        let mut word_only = false;
        for (i, s) in stages.iter().enumerate() {
            if i > 0 {
                all.push(small(" → ".into()));
            }
            // Its sign doesn't stand apart from it at the end of a row.
            let name = plain(&s.name).replace(' ', "\u{a0}");
            all.push(match r.passed.get(&s.name) {
                Some(p) if Some(i) != here => {
                    let sure = p.by >= By::Check;
                    word_only |= !sure;
                    let yes = match p.by {
                        By::Owner => format!(", your yes {}", on_day(p.at, self.at)),
                        _ => String::new(),
                    };
                    match sure {
                        true => Span::styled(format!("✓\u{a0}{name}{yes}"), green()),
                        false => Span::raw(format!("◐\u{a0}{name}")),
                    }
                }
                _ if Some(i) == here => Span::styled(format!("●\u{a0}{name}"), bold()),
                // It went past this one, and nobody says that it passed.
                _ if here.is_none_or(|h| i < h) => small(name),
                _ => small(format!("○\u{a0}{name}")),
            });
        }
        if word_only {
            all.push(small("   ◐ a session's word only".into()));
        }
        if !all.is_empty() {
            self.inside("How far", all, head);
        }
    }

    fn parts(&mut self, n: u64, head: &Spot) {
        let l = &self.read.whole;
        let its: Vec<(u64, &Request)> = (l.requests.iter())
            .filter(|(_, p)| p.parent == Some(n))
            .map(|(m, p)| (*m, p))
            .collect();
        if its.is_empty() {
            return;
        }
        let label = match its.len() {
            1 => "Its 1 part".into(),
            n => format!("Its {n} parts"),
        };
        let (done, left): (Vec<_>, Vec<_>) = its.iter().partition(|(_, p)| p.closed_at.is_some());
        let mut all: Spans = Vec::new();
        let few = self.width < WIDE && done.len() > 1;
        if few {
            all.push(Span::styled(format!("✓\u{a0}{} done", done.len()), green()));
        }
        for (m, p) in done.iter().filter(|_| !few).chain(&left) {
            if !all.is_empty() {
                all.push(Span::raw("  "));
            }
            let name = plain(&p.title);
            // Whether pooltime or the owner looked, or a session only said so.
            let sure = p.passed.values().all(|p| p.by >= By::Check);
            all.push(match (p.closed_at, self.stood(*m).state) {
                (Some(_), _) if p.dropped => Span::styled(format!("–\u{a0}{name}"), grey()),
                (Some(_), _) if sure => Span::styled(format!("✓\u{a0}{name}"), green()),
                (Some(_), _) => Span::raw(format!("◐\u{a0}{name}")),
                (_, Some(State::Working)) => {
                    Span::styled(format!("●\u{a0}{name}"), Style::new().fg(Color::White))
                }
                (_, Some(State::Stuck)) => {
                    Span::styled(format!("!\u{a0}{name}"), Style::new().fg(RED))
                }
                _ => Span::styled(format!("○\u{a0}{name}"), grey()),
            });
        }
        self.inside(&label, all, head);
    }

    /// What can be done about an open request.
    fn deeds(&mut self, n: u64) {
        let r = &self.read.whole.requests[&n];
        let offer = press::offer(self.read, n, &self.stood(n));
        if let Some(o) = offer.filter(|_| data::stands_by_server(self.read)) {
            self.deed(Spot::Fine(n), format!("1 {}", o.label()), &o.more());
            self.deed(Spot::Missing(n), "2 Something is missing…".into(), "");
        }
        for w in &r.who {
            let Some(s) = data::session(self.app, &w.id) else {
                continue;
            };
            let spot = Spot::On(n, s.info.session_id.clone());
            let label = format!("→ Open its session, {}", self.read.short(&s.info.name));
            self.deed(spot, label, "");
        }
        for (i, link) in r.links.iter().enumerate() {
            let label = match link_of(link) {
                Some((kind, number)) => format!("▣ {kind} #{number}"),
                None => format!("▣ {}", plain(link)),
            };
            self.deed(Spot::Link(n, i), label, "in your browser");
        }
        let spot = Spot::Tell(n);
        let style = self.style(&spot, Style::new());
        let lead = vec![self.lead(&spot, 3, 5), Span::styled("✎ ", style)];
        let typed = self.page.words.tell.get(&n);
        let hint = match self.page.lacks(n) {
            true => LACKS,
            false => "Tell the assistant something about this",
        };
        self.typed(lead, typed, hint, style, spot);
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
        let there = (r.who.iter()).filter(|w| data::session(self.app, &w.id).is_some());
        let mut what: Vec<String> = match there.count() {
            0 => Vec::new(),
            1 => vec!["the session".into()],
            n => vec![format!("the {n} sessions")],
        };
        let links = r.links.iter().filter_map(|l| link_of(l));
        let pulls = links.filter(|(kind, _)| *kind == "Pull request");
        what.extend(pulls.map(|(_, number)| format!("#{number}")));
        what.join(" and ")
    }
}

/// Since when what was done for a finished request is there.
pub(in super::super) fn live_since(s: &Stood) -> Option<u64> {
    s.live.as_ref().and_then(|l| l.since)
}

/// The newest first, for what is over.
pub(super) fn newest(s: &Stood, r: &Request) -> Reverse<Option<u64>> {
    Reverse(r.closed_at.or(live_since(s)))
}
