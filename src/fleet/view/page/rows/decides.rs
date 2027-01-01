//! What the assistant decides by itself, as the list shows it: a change of it in a frame of its own, and
//! what it decided since the owner was last here. All of it is on the assistant's own page (`itself`).

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::super::model::{age, plain, wrap};
use super::super::super::news::cut;
use super::super::super::ui::{grey, AMBER, RED};
use super::super::levels::{self, Went};
use super::super::{data, script, Fold, Held, HeldState, Key, Open, Spot};
use super::{bold, ends, fit, green, scripts, width, Builder, LOW, NARROW};
use crate::fleet::list::levels::{Area, Change, Decision, Level, Moved, Mover, Said, What};

/// The columns of a level's name with its sign, and of an area's.
pub(super) const LEVEL: usize = 20;
pub(super) const AREA: usize = 17;

/// What can't be chosen yet.
fn faint() -> Style {
    Style::new().fg(super::DARK_GREY)
}

/// `●●○ ask about some`
pub(super) fn level(l: Level) -> Vec<Span<'static>> {
    let n = 1 + Level::ALL.iter().position(|x| *x == l).unwrap_or(0);
    vec![
        Span::raw("●".repeat(n)),
        Span::styled("○".repeat(3 - n), grey()),
        Span::raw(format!(" {}", l.name())),
    ]
}

pub(super) fn fill(mut spans: Vec<Span<'static>>, to: usize) -> Vec<Span<'static>> {
    let gap = to.saturating_sub(width(&spans));
    spans.push(Span::raw(" ".repeat(gap)));
    spans
}

/// What a change is called.
pub(super) fn name(c: &Change) -> String {
    match &c.what {
        What::Rule { area, .. } => format!("{}, a new rule", area.name()),
        What::Level { area, .. } => area.name().to_owned(),
        What::Stages { .. } | What::Check { .. } => scripts::name(c),
    }
}

/// The same with what it is a part of.
fn title(c: &Change) -> String {
    let of = match &c.what {
        What::Level { .. } | What::Rule { .. } => "What it decides",
        What::Stages { .. } | What::Check { .. } => "How work gets done",
    };
    format!("{of}: {}", name(c))
}

impl Builder<'_> {
    /// The changes that the assistant proposes, apart from the questions, and what it will do that
    /// can't be undone.
    pub(super) fn changes(&mut self) {
        let read = self.read;
        let its = self.page.changes.iter();
        let its = its.filter_map(|n| Some((*n, read.whole.changes.get(n)?)));
        for (i, (n, c)) in its.enumerate() {
            if i == 0 {
                self.gap();
            }
            let key = Key::Change(n);
            let held = self.app.held(&key);
            if self.page.open_question() == Some(&key) {
                self.framed_change(&key, c);
            } else if self.app.waits(&key) {
                self.closed_change(&key, c);
            } else if held.is_some_and(Held::is_yes)
                || held.is_none() && levels::went(read, n, c) == Went::Holds
            {
                self.changed(n, c, held);
            } else {
                self.no_change(&key, c, held);
            }
        }
        let unknown = read.whole.changes.values();
        let unknown = unknown.filter(|c| c.open() && !levels::here(c)).count();
        if unknown > 0 {
            let what = match unknown {
                1 => "1 change that waits for you can't be shown here".to_owned(),
                n => format!("{n} changes that wait for you can't be shown here"),
            };
            self.gap();
            let text = format!("! {what}: update pooltime, or have it proposed again.");
            self.text(&text, 1, Style::new().fg(AMBER), None);
        }
        let (at, coming) = (self.at, read.whole.decisions.iter());
        for (i, (n, d)) in coming.filter(|(_, d)| d.waits(at)).enumerate() {
            if i == 0 {
                self.gap();
            }
            self.announced(*n, d);
        }
    }

    fn closed_change(&mut self, key: &Key, c: &Change) {
        let spot = Spot::Question(key.clone());
        let mut left = self.sign(&spot, "⇄", Style::new().fg(AMBER));
        // Where there is little room, both levels say what it is about.
        let title = match self.width < NARROW {
            true => name(c),
            false => title(c),
        };
        left.push(Span::styled(title, self.style(&spot, Style::new())));
        left.push(Span::raw("   "));
        match &c.what {
            What::Level { from, to, .. } => {
                left.extend(level(*from));
                left.push(Span::styled(" → ", grey()));
                left.extend(level(*to));
            }
            What::Rule { text, .. } => left.push(Span::styled(plain(text), grey())),
            What::Stages { .. } | What::Check { .. } => {}
        }
        let who = c.by.as_ref().map(|w| self.read.short(&w.name));
        let who = self.who(&who.unwrap_or_default(), Some(c.at));
        let line = ends(left, who, self.width);
        self.push(line, Some(spot));
    }

    /// Rows in a frame with `title` in its upper edge. What `inside` makes starts at column 0; the
    /// frame puts it where a question's text stands. Whether a row had no room. For whatever else needs the owner's yes, too.
    pub(super) fn framed(
        &mut self,
        title: Vec<Span<'static>>,
        spot: &Spot,
        colour: Style,
        inside: impl FnOnce(&mut Self),
    ) -> bool {
        let blank = self.height >= LOW;
        let all = self.width;
        self.width = all.saturating_sub(5);
        let before = std::mem::take(&mut self.out);
        inside(self);
        let rows = std::mem::replace(&mut self.out, before);
        self.width = all;
        let title = fit(title, all.saturating_sub(7));
        let rest = all.saturating_sub(6 + width(&title));
        let top = [
            vec![Span::styled(" ╭─ ", colour)],
            title,
            vec![Span::styled(format!(" {}╮", "─".repeat(rest)), colour)],
        ];
        self.push(top.concat(), Some(spot.clone()));
        let side = |b: &mut Self| {
            let line = Line::styled(format!(" │{}│", " ".repeat(all.saturating_sub(3))), colour);
            b.push(line, None);
        };
        if blank {
            side(self);
        }
        let room = all.saturating_sub(5);
        let cut = rows.iter().any(|r| r.line.width() > room);
        for mut r in rows {
            let spans = fit(r.line.spans, all.saturating_sub(5));
            let gap = all.saturating_sub(4 + width(&spans));
            let end = Span::styled(format!("{}│", " ".repeat(gap)), colour);
            let line = [vec![Span::styled(" │ ", colour)], spans, vec![end]];
            r.line = Line::from(line.concat()).style(r.line.style);
            r.cursor = r.cursor.map(|c| c + 3);
            self.out.push(r);
        }
        if blank {
            side(self);
        }
        let end = format!(" ╰{}╯", "─".repeat(all.saturating_sub(3)));
        self.push(Line::styled(end, colour), None);
        if self.height >= LOW {
            self.gap();
        }
        cut
    }

    fn framed_change(&mut self, key: &Key, c: &Change) {
        self.page.scripts.no_yes.set(None);
        match c.what {
            What::Check { .. } => self.framed_script(key, c),
            _ => self.framed_as(key, c, true),
        }
    }

    /// The frame; `whole`: with all of the script in it, if it is about one.
    pub(super) fn framed_as(&mut self, key: &Key, c: &Change, whole: bool) {
        let head = Spot::Question(key.clone());
        let title = vec![Span::styled(title(c), bold())];
        let amber = Style::new().fg(AMBER);
        let choices = self.offers(c);
        let deletes = match script::text_of(c) {
            Some(s) => crate::fleet::list::reading::deletes(s).len(),
            None => 0,
        };
        let cut = self.framed(title, &head, amber, |b| {
            let no_yes = match &c.what {
                What::Check { .. } => b.script(c, &head, whole),
                What::Stages { .. } => {
                    b.other_stages(c, &head);
                    None
                }
                What::Level { .. } | What::Rule { .. } => {
                    b.says(c, &head);
                    None
                }
            };
            b.page.scripts.no_yes.set(no_yes);
            // What has no room is gone through with ↓, a window at a time.
            let long = b.out.len() + 3 + levels::SAYS.len() + 1 > b.room;
            let step = b.room.saturating_sub(2).max(1);
            for (i, r) in b.out.iter_mut().enumerate().filter(|_| long) {
                // What can be opened stays that.
                if i >= step && r.spot.as_ref().is_none_or(|s| *s == head) {
                    r.spot = Some(Spot::Read(key.clone(), i / step));
                }
            }
            b.gap();
            for (i, says) in choices.iter().enumerate() {
                let spot = Spot::Choice(key.clone(), i + 1);
                let no = no_yes.filter(|_| i == 0);
                let style = b.style(&spot, Style::new());
                let style = if no.is_some() {
                    b.style(&spot, faint())
                } else {
                    style
                };
                let text = Span::styled(format!("{} {says}", i + 1), style);
                let mut line = vec![b.lead(&spot, 0, 2), text];
                match no {
                    Some(why) => {
                        line.push(Span::styled(format!("   {}", why.says()), grey()));
                    }
                    None if i == 0 && deletes > 0 => {
                        let of = if deletes == 1 { "" } else { "s" };
                        let with = format!(", with the {deletes} delete{of}");
                        line.push(Span::styled(with, Style::new().fg(RED)));
                    }
                    None => {}
                }
                b.push(Line::from(fit(line, b.width)), Some(spot));
            }
            let n = levels::SAYS.len() + 1;
            let spot = Spot::Choice(key.clone(), n);
            let style = b.style(&spot, Style::new());
            let sign = Span::styled(format!("{n} ✎ "), style);
            let lead = vec![b.lead(&spot, 0, 2), sign];
            let typed = b.page.words.own.get(key);
            b.typed(lead, typed, "In my own words", style, spot);
        });
        self.page.view.cut.set(cut);
    }

    /// All that a yes is to: how it is, how it would be, and why.
    fn says(&mut self, c: &Change, head: &Spot) {
        let (area, from, to, today, then) = match &c.what {
            What::Level {
                area,
                from,
                to,
                today,
                then,
            } => (*area, *from, *to, today, vec![Span::raw(plain(then))]),
            What::Rule {
                area,
                level,
                today,
                text,
            } => {
                let text = format!("New rule: {}", plain(text));
                let then = vec![Span::styled(text, bold())];
                (*area, *level, *level, today, then)
            }
            What::Stages { .. } | What::Check { .. } => return,
        };
        // Of a rule the assistant wrote what it says about today: that is no word of pooltime's.
        let rule = matches!(c.what, What::Rule { .. });
        let does = self.read.does(area, from).filter(|_| rule);
        let own = does.map(|_| plain(today));
        let today = does.map_or(today, |o| &o.does);
        let today = vec![Span::raw(plain(today))];
        self.at_level("Today", from, today, head);
        self.at_level("From now on", to, then, head);
        self.gap();
        let label = if self.width >= NARROW { 15 } else { 0 };
        let first = self.out.len();
        if let Some(n) = c.counted {
            let mut text = format!(
                "{} of {} times you said yes to it and changed nothing.",
                n.plain, n.answers
            );
            if n.others > 0 {
                let area = area.name();
                text += &format!(
                    " It says {} more in {area} are about other things.",
                    n.others
                );
            }
            if !c.examples.is_empty() {
                text += " For example:";
            }
            self.text(&text, label, Style::new(), Some(head.clone()));
        }
        self.examples(c, label, head);
        if let Some(said) = &c.said {
            let text = format!("You wrote: “{}”", plain(said));
            self.text(&text, label, Style::new(), Some(head.clone()));
        }
        let says: Vec<_> = own.into_iter().chain([plain(&c.why)]).collect();
        let says = says.join(" ");
        if !says.trim().is_empty() {
            let text = format!("It says: {}", says.trim());
            self.text(&text, label, grey(), Some(head.clone()));
        }
        if let Some(r) = self.out.get_mut(first).filter(|_| label > 0) {
            r.line.spans[0] = Span::styled(format!("{:<label$}", "Why"), grey());
        }
        let asked = self.read.whole.questions.values();
        let asked = asked.filter(|q| q.open() && q.areas.contains_key(&area));
        if asked.count() > 0 && from != to {
            self.gap();
            let text = "What it has asked already stays yours to answer.";
            self.text(text, 0, grey(), Some(head.clone()));
        }
    }

    /// A level under its `label`, and what it lets the assistant do.
    fn at_level(&mut self, label: &str, l: Level, does: Vec<Span<'static>>, head: &Spot) {
        let label = Span::styled(label.to_owned(), grey());
        let lead = fill(vec![label], 15);
        let head = Some(head.clone());
        let (text, style) = (does[0].content.to_string(), does[0].style);
        if self.width < 85 {
            self.push([lead, level(l)].concat(), head.clone());
            let indent = if self.width >= NARROW { 15 } else { 2 };
            return self.text(&text, indent, style, head);
        }
        let lead = [lead, fill(level(l), LEVEL)].concat();
        let indent = width(&lead);
        for (i, t) in wrap(&text, self.width - indent).into_iter().enumerate() {
            let lead = match i {
                0 => lead.clone(),
                _ => vec![Span::raw(" ".repeat(indent))],
            };
            self.push([lead, vec![Span::styled(t, style)]].concat(), head.clone());
        }
    }

    /// Answers of theirs, each with what would have happened instead: in columns where they fit.
    fn examples(&mut self, c: &Change, indent: usize, head: &Spot) {
        let of = |e: &crate::fleet::list::levels::Example| {
            let said = format!("you: {}", plain(&e.said));
            [format!("“{}”", plain(&e.text)), said, plain(&e.would)]
        };
        let all: Vec<_> = c.examples.iter().map(of).collect();
        let most = |i: usize| all.iter().map(|e| e[i].width()).max().unwrap_or(0);
        let (a, b) = (most(0) + 3, most(1) + 3);
        let fits = indent + a + b + most(2) <= self.width;
        for [text, said, would] in all {
            if !fits {
                self.text(&text, indent, Style::new(), Some(head.clone()));
                let lead = format!("{}{said} → ", " ".repeat(indent + 2));
                if lead.width() + would.width() <= self.width {
                    let line = vec![Span::raw(lead), Span::styled(would, bold())];
                    self.push(line, Some(head.clone()));
                } else {
                    self.text(&said, indent + 2, Style::new(), Some(head.clone()));
                    self.text(&would, indent + 2, bold(), Some(head.clone()));
                }
                continue;
            }
            let line = fill(
                vec![Span::raw(" ".repeat(indent)), Span::raw(text)],
                indent + a,
            );
            let line = fill([line, vec![Span::raw(said)]].concat(), indent + a + b);
            let line = [line, vec![Span::styled(would, bold())]].concat();
            self.push(line, Some(head.clone()));
        }
    }

    /// The frame after their yes: what holds, or when it will.
    fn changed(&mut self, n: u64, c: &Change, held: Option<&Held>) {
        let head = Spot::Question(Key::Change(n));
        let title = match held {
            Some(_) => vec![Span::styled(title(c), bold())],
            None => vec![
                Span::styled("✓ ", green()),
                Span::styled(format!("Changed: {}", name(c)), bold()),
            ],
        };
        let when = match held.map(|h| &h.state) {
            None => {
                let at = c.verdict.as_ref().map_or(self.at, |v| v.at);
                format!("since {}, on your yes", data::when(at, self.at, None))
            }
            Some(HeldState::Holding) => {
                let left = held.map_or(0, |h| h.left(self.now));
                format!("starts in {left}s, on your yes")
            }
            Some(HeldState::Waiting) if self.app.can_change(&Key::Change(n)) => {
                "not yet: the server doesn't answer".into()
            }
            Some(HeldState::Waiting) => "not confirmed yet, tried again".into(),
            Some(HeldState::Sending | HeldState::Sent(_)) => "your yes is on its way".into(),
        };
        let (to, text, back) = match &c.what {
            What::Level {
                area,
                from,
                to,
                then,
                ..
            } => {
                let brief = self.read.does(*area, *from).map_or("", |o| &o.brief);
                let brief = Some(brief).filter(|b| b.starts_with("before "));
                let brief = brief.map_or(String::new(), |b| format!(" {b}"));
                (*to, plain(then), format!("{}{brief}", from.name()))
            }
            What::Rule { level, text, .. } => (*level, plain(text), "without this rule".to_owned()),
            What::Stages { .. } | What::Check { .. } => {
                let (first, rest) = when.split_at(1);
                let when = format!("{}{rest}", first.to_uppercase());
                let says = self.holds_now(c, &when);
                let back = self.back(c, held.is_some());
                let can = held.is_none() || self.app.can_change(&Key::Change(n));
                self.framed(title, &head, grey(), |b| {
                    for t in &says {
                        b.text(t, 0, Style::new(), Some(head.clone()));
                    }
                    if can {
                        b.take_back(n, &back);
                    }
                });
                return;
            }
        };
        let can = held.is_none() || self.app.can_change(&Key::Change(n));
        self.framed(title, &head, grey(), |b| {
            let line = [level(to), vec![Span::raw(format!("  {when}"))]].concat();
            b.push(line, Some(head.clone()));
            b.text(&text, 0, Style::new(), Some(head.clone()));
            if can {
                b.take_back(n, &back);
            }
        });
    }

    fn take_back(&mut self, n: u64, back: &str) {
        self.gap();
        let spot = Spot::Back(n);
        let text = format!("Take it back: {back}");
        let text = Span::styled(text, self.style(&spot, Style::new()));
        self.push(vec![self.lead(&spot, 0, 2), text], Some(spot));
    }

    /// One that brings nothing, or no longer does, in a row.
    fn no_change(&mut self, key: &Key, c: &Change, held: Option<&Held>) {
        let spot = Spot::Question(key.clone());
        let Key::Change(n) = key else { return };
        let title = title(c);
        let choices = self.offers(c);
        let own = |m: u64| Some(plain(&self.read.whole.messages.get(&m)?.text));
        let answer = match (held, &c.verdict) {
            (Some(h), _) => h.words.as_deref().map(plain).or_else(|| {
                let says = choices.get(h.picked?.checked_sub(1)?)?;
                Some(says.clone())
            }),
            (None, Some(v)) => match v.said {
                Said::Yes => None,
                Said::No => Some(choices[1].clone()),
                Said::Never => Some(choices[2].clone()),
                Said::Words => v.message.and_then(own),
            },
            (None, None) => None,
        };
        let right = held.map_or(Vec::new(), |h| self.on_its_way(h, "", self.on(&spot), key));
        if let Some(a) = answer {
            let how = (a, Style::new());
            return self.ended(&spot, ("✓", green()), &title, how, right, 43);
        }
        let how = match levels::went(self.read, *n, c) {
            Went::Back => "your yes, and changed again since".to_owned(),
            _ => {
                let why = c.settled.as_deref().unwrap_or_default();
                format!("no longer proposed: {}", plain(why))
            }
        };
        self.ended(&spot, ("–", grey()), &title, (how, grey()), right, 0);
    }

    /// What can't be undone, and is done unless they say no.
    fn announced(&mut self, n: u64, d: &Decision) {
        let spot = Spot::Decision(n);
        let mut left = self.sign(&spot, "!", Style::new().fg(AMBER));
        left.push(Span::styled(
            plain(&d.what),
            self.style(&spot, Style::new()),
        ));
        let when = match d.not_before.filter(|at| *at > self.at) {
            Some(at) => format!("in {} unless you say no", age(at, Some(self.at))),
            None => "any time now unless you say no".into(),
        };
        let right = vec![Span::styled(when, Style::new().fg(AMBER))];
        let cut_off = width(&left) + width(&right) + 2 > self.width;
        self.push(ends(left, right, self.width), Some(spot));
        if self.page.open == Some(Open::Decision(n)) {
            let what = plain(&d.what);
            if cut_off {
                self.text(&what, 5, Style::new(), None);
            }
            let why = plain(&d.why);
            let text = format!("Why: {}. It can't be undone.", why.trim_end_matches('.'));
            self.text(&text, 5, Style::new(), None);
            self.deed(Spot::UndoYes(n), "1 No, don't do it".into(), "");
        }
    }

    // What came since they were here.

    /// What was decided without them since `since`, the newest first.
    pub(super) fn decided(&mut self, its: &[(u64, &Decision)]) {
        if its.is_empty() {
            return;
        }
        let names: Vec<_> = its.iter().map(|(_, d)| plain(&d.what)).collect();
        let names = names.join(", ");
        self.fold(
            Fold::Decided,
            "decided without you",
            Some(its.len()),
            &names,
        );
        if self.unfolded(Fold::Decided) {
            for (n, d) in its {
                self.decision(*n, d);
            }
        }
    }

    /// An area whose level isn't what it was.
    pub(super) fn moved(&mut self, m: &Moved) {
        let l = &self.read.whole;
        let clock = data::clock(m.at, None);
        let why = match m.by {
            Mover::Owner => format!("you set it, {clock}"),
            Mover::Yes => format!("your yes, {clock}"),
            Mover::Undone => {
                let d = m.decision.and_then(|n| l.decisions.get(&n));
                let what = d.map_or("a decision".into(), |d| format!("“{}”", plain(&d.what)));
                format!("you undid {what}, so it asks again")
            }
            Mover::Against => "you chose against its pick, so it asks again".into(),
            Mover::Assistant => format!("the assistant asks you more: {}", plain(&m.why)),
        };
        let mut left = vec![Span::raw(" ⇄ "), Span::raw(m.area.name()), Span::raw("   ")];
        left.extend(level(m.from));
        left.push(Span::styled(" → ", grey()));
        left.extend(level(m.to));
        let right = self.who("", Some(m.at));
        let fits = width(&left) + 3 + why.width() + width(&right) + 2 <= self.width;
        if fits {
            left.push(Span::styled(format!("   {why}"), grey()));
        }
        self.push(ends(left, right, self.width), None);
        if !fits {
            self.text(&why, 3, grey(), None);
        }
    }

    /// What it went by: the rule, else the levels.
    fn by(&self, d: &Decision) -> String {
        let l = &self.read.whole;
        if let Some(r) = d.rule.and_then(|n| l.rules.get(&n)) {
            return format!("by {}: {}", r.area.name(), plain(&r.text));
        }
        let one = |(a, l): (&Area, &Level)| format!("{}: {}", a.name(), l.name());
        let all: Vec<_> = d.areas.iter().map(one).collect();
        format!("by {}", all.join(", "))
    }

    /// Something it decided, with what it went by.
    fn decision(&mut self, n: u64, d: &Decision) {
        let spot = Spot::Decision(n);
        let indent = 3;
        let cost = d.cost.as_ref().map_or(String::new(), |c| format!(", {c}"));
        let says = match d.undone_at {
            Some(_) => "you undid it".to_owned(),
            None if d.areas.keys().all(|a| *a == Area::Cleanup) => plain(&d.why),
            None => format!("{}, {}{cost}", plain(&d.why), self.by(d)),
        };
        let what = plain(&d.what);
        let right = self.who("", d.gone_at);
        let col = match says.is_empty() {
            true => self.width.saturating_sub(width(&right) + 2),
            false => self.column(),
        };
        let short = cut(&what, col.saturating_sub(indent + 2));
        let cut_off = short != what;
        let whole = !cut_off && col + says.width() + width(&right) + 2 <= self.width;
        let short = Span::styled(short, self.style(&spot, Style::new()));
        let left = fill(vec![self.lead(&spot, indent - 3, indent), short], col);
        let open = self.page.open == Some(Open::Decision(n));
        // Open, it stands under the row, all of it.
        let beside = if open && !whole {
            String::new()
        } else {
            says.clone()
        };
        let left = [left, vec![Span::styled(beside, grey())]].concat();
        self.push(ends(left, right, self.width), Some(spot.clone()));
        if !open {
            return;
        }
        let deep = indent + 2;
        if !whole {
            let all = match cut_off {
                true => format!("{what}: {says}"),
                false => says,
            };
            self.text(&all, deep, grey(), Some(spot));
        }
        self.about_decision(n, d, deep);
    }

    /// What can be done about an open decision.
    pub(super) fn about_decision(&mut self, n: u64, d: &Decision, deep: usize) {
        if self.page.undoing == Some(n) {
            return self.undoing(n, d, deep);
        }
        if d.undone_at.is_none() && d.undo.is_some() {
            let more = "says first what that takes";
            self.deed_at(Spot::Undo(n), "Undo it…".into(), more, deep);
        }
        for a in levels::again(self.read, d) {
            let brief = self.read.does(a, Level::Ask).map_or("", |o| &o.brief);
            let label = match brief.starts_with("before ") {
                true => format!("Ask me again {brief}"),
                false => format!("Ask me again about {}", a.name().to_lowercase()),
            };
            self.deed_at(Spot::Again(n, a), label, "", deep);
        }
    }

    fn undoing(&mut self, n: u64, d: &Decision, indent: usize) {
        let takes = plain(d.undo.as_deref().unwrap_or_default());
        let mut text = format!("To undo it: {}.", takes.trim_end_matches('.'));
        let lower = d
            .areas
            .iter()
            .filter(|(a, need)| self.read.whole.level(**a) >= **need);
        let lower: Vec<_> = lower
            .map(|(a, need)| format!("{} goes to “{}”", a.name(), a.below(*need).name()))
            .collect();
        if !lower.is_empty() {
            text += &format!(" {}.", lower.join(", "));
        }
        let rule = d.rule.and_then(|l| self.read.whole.rules.get(&l));
        if let Some(r) = rule.filter(|r| r.change.is_some() && r.ended_at.is_none()) {
            text += &format!(" The rule “{}” ends.", plain(&r.text));
        }
        // A click on it is none.
        self.text(&text, indent, Style::new(), None);
        self.deed_at(Spot::UndoYes(n), "1 Undo it".into(), "", indent);
        self.deed_at(Spot::UndoNo(n), "2 Keep it".into(), "", indent);
    }

    // A level.

    /// Level `n` of an area, with what it lets the assistant do.
    pub(super) fn one_level(&mut self, a: Area, n: usize, o: &data::Offered) {
        let spot = Spot::Level(a, o.level);
        let number = match a {
            // There a number is the limit.
            Area::Money => String::new(),
            _ => format!("{n} "),
        };
        let number = Span::styled(number, self.style(&spot, Style::new()));
        let lead = [vec![self.lead(&spot, 3, 5), number], level(o.level)].concat();
        let style = super::itself::lit_text(self.on(&spot));
        let (lead, indent) = match self.width >= NARROW {
            true => (fill(lead, 7 + LEVEL), 7 + LEVEL),
            false => {
                self.push(lead, Some(spot.clone()));
                (vec![Span::raw(" ".repeat(7))], 7)
            }
        };
        let room = self.width.saturating_sub(indent + 1);
        let does = plain(&o.does);
        // On its own page each sentence has its line: what it does, and what it still asks.
        let text: Vec<String> = match self.page.behind.is_some() {
            true => does
                .split_inclusive(". ")
                .flat_map(|t| wrap(t, room))
                .collect(),
            false => wrap(&does, room),
        };
        for (i, t) in text.into_iter().enumerate() {
            let lead = match i {
                0 => lead.clone(),
                _ => vec![Span::raw(" ".repeat(indent))],
            };
            let line = [lead, vec![Span::styled(t, style)]].concat();
            self.push(line, Some(spot.clone()));
        }
    }
}
