//! The assistant's own page, behind its list: whether it is on, what it may decide by itself, how work
//! gets done here, and its sessions. Nothing of this stands on the list, and no work stands here.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::super::model::{
    activity_of, age, plain, row_age, summary, work_group, Group as Work,
};
use super::super::super::news::cut;
use super::super::super::ui::{grey, AMBER, GREEN, RED};
use super::super::{data, levels, script, Fold, Open, Spot};
use super::decides::{fill, level, name, AREA, LEVEL};
use super::{bold, ends, fit, green, on_day, width, Builder, Part, LOW, NARROW, WIDE};
use crate::fleet::list::checks::Fact;
use crate::fleet::list::levels::{Area, Decision, Level, Mover, Said, What, MONTH};
use crate::fleet::list::{Group, Running, Stage};
use crate::fleet::proto::{ActivityKind, FleetSession};

/// The rows of an area's decisions before the rest is one line.
const LATEST: usize = 2;

/// Why an assistant can't be paused or turned off from here.
pub(in super::super) enum NoTurn {
    Off,
    /// The server doesn't say which sessions are the assistant's.
    OldServer,
    NotHere,
}

impl NoTurn {
    pub fn of(read: &data::Read) -> NoTurn {
        match (read.whole.about.running, read.approved_at) {
            (Running::Off, _) => NoTurn::Off,
            (_, Some(_)) => NoTurn::OldServer,
            (_, None) => NoTurn::NotHere,
        }
    }
}

/// The first decision in area `a` that only "N more" stood for.
pub(in super::super) fn first_of_more(read: &data::Read, a: Area) -> Option<u64> {
    let its = data::decided(read, read.now.saturating_sub(MONTH), Some(a));
    its.get(LATEST).map(|(n, _)| *n)
}
/// From this many columns an area's row says who set it, and from this many also how often it decided.
const WHO: usize = 113;
const COUNT: usize = 135;
/// The columns of who set an area, and of a session's name and of what it is on.
const SET: usize = 27;
const NAME: usize = 15;
const ON: usize = 33;

/// `1 decision in 30 days`.
fn decisions(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "1 decision in 30 days".into(),
        n => format!("{n} decisions in 30 days"),
    }
}

/// How a session is, in a word.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Is {
    AtWork,
    Asks,
    Idle,
    Scheduled,
    Offline,
    Done,
}

/// How `s` is; `asked`: a question on the list is about what it works on.
fn is(read: &data::Read, s: &FleetSession, asked: bool) -> Is {
    if s.offline_since.is_some() {
        return Is::Offline;
    }
    if data::asks(Some(read), s) {
        return Is::Asks;
    }
    match work_group(&s.info) {
        Work::Working => Is::AtWork,
        // It waits for that, and for nothing else.
        _ if asked => Is::Asks,
        Work::Scheduled => Is::Scheduled,
        Work::Completed => Is::Done,
        _ => Is::Idle,
    }
}

impl Is {
    const ALL: [Is; 6] = [
        Is::AtWork,
        Is::Asks,
        Is::Idle,
        Is::Scheduled,
        Is::Offline,
        Is::Done,
    ];

    fn says(self) -> &'static str {
        match self {
            Is::AtWork => "at work",
            Is::Asks => "asks you",
            Is::Idle => "idle",
            Is::Scheduled => "scheduled",
            Is::Offline => "offline",
            Is::Done => "done",
        }
    }
}

impl<'a> Builder<'a> {
    /// The line on the list that leads here.
    pub(super) fn leads_to_itself(&mut self) {
        self.part = Part::Assistant;
        self.part_gap();
        self.band("The assistant", bold(), "");
        let spot = Spot::Assistant;
        let n = self.its_own().0.len();
        let wide = self.width >= WIDE;
        let runs = match (wide, n) {
            (_, 0) => String::new(),
            (true, 1) => " and runs 1 session".into(),
            (true, n) => format!(" and runs {n} sessions"),
            (false, 1) => ", 1 session".into(),
            (false, n) => format!(", {n} sessions"),
        };
        let can = self.app.turns(&self.page.list).is_some();
        let rest = match (wide, can) {
            (true, true) => "Its settings, its sessions, pause or turn off",
            (true, false) => "Its settings, its sessions",
            (false, true) => "Settings, sessions, pause",
            (false, false) => "Settings, sessions",
        };
        let text = format!("{}{runs}.   {rest}", self.how_it_is());
        let mut line = self.sign(&spot, "▸", grey());
        line.push(Span::styled(text, self.style(&spot, Style::new())));
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    fn how_it_is(&self) -> &'static str {
        match self.read.whole.about.running {
            Running::On => "It is on",
            Running::Paused => "It is paused",
            Running::Off => "It is off",
            Running::SettingUp => "It is being set up",
        }
    }

    pub(super) fn itself(&mut self) {
        self.part = Part::Itself;
        self.is_on();
        self.may_decide();
        self.how_work_gets_done();
        self.its_sessions();
    }

    /// Whether it is on, where and since when, and the way to pause it.
    fn is_on(&mut self) {
        let on = self.read.whole.about.running == Running::On;
        let wide = self.width >= WIDE;
        let sign = Span::styled(" ● ", if on { green() } else { grey() });
        let mut line = vec![sign, Span::styled(self.how_it_is(), bold())];
        let machine = data::assistant(self.app, self.read).map(|s| plain(&s.machine));
        let machine = machine.map(|m| match wide {
            true => format!("on the machine {m}"),
            false => format!("on {m}"),
        });
        let since = self.read.approved_at.map(|at| match wide {
            true => format!("set up {}", on_day(at, self.at)),
            false => format!("since {}", data::day(at, self.at, None)),
        });
        let dot = if wide { " · " } else { ", " };
        let more: Vec<_> = machine.into_iter().chain(since).collect();
        if !more.is_empty() {
            line.push(Span::styled(format!("   {}", more.join(dot)), grey()));
        }
        self.push(Line::from(fit(line, self.width)), None);
        let Some(h) = self.app.turns(&self.page.list) else {
            let text = match NoTurn::of(self.read) {
                NoTurn::Off => return,
                NoTurn::OldServer => "To pause it here, the fleet server has to be updated first.",
                NoTurn::NotHere => {
                    "It was not set up here: to stop it, stop its session in your session list."
                }
            };
            return self.text(text, 3, grey(), None);
        };
        let says = match h.running {
            Running::Paused => "Let it go on or turn it off…",
            _ => "Pause it or turn it off…",
        };
        let spot = Spot::Turn;
        let mut line = self.sign(&spot, "▸", Style::new());
        line.push(Span::styled(says, self.style(&spot, Style::new())));
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    // What it may decide by itself.

    fn may_decide(&mut self) {
        self.part = Part::Decides;
        self.part_gap();
        let picks = match data::picks(self.read) {
            (_, 0) => String::new(),
            (same, all) => format!("its pick was yours {same} of {all} times"),
        };
        self.band("What it may decide by itself", bold(), &picks);
        if self.read.offered.is_empty() {
            // The server is from before there were levels.
            return self.text("Nothing yet: it asks you.", 3, grey(), None);
        }
        let open = self.page.behind.as_ref().and_then(|b| b.area);
        for a in Area::ALL {
            if self.read.offered.contains_key(&a) {
                self.area(a, open == Some(a));
            }
        }
        self.rules();
        self.never();
        if self.width >= WIDE && self.height >= LOW {
            let text = "When two of these apply, the stricter one counts.";
            self.text(text, 3, grey(), None);
        }
    }

    /// Who put `a` at its level and when, and whether that was just now.
    fn set_by(&self, a: Area) -> (String, bool) {
        let approved = self.read.approved_at;
        let Some(m) = self.read.whole.moved(a) else {
            let from = match approved {
                Some(_) => "unchanged since the set-up",
                None => "unchanged from the start",
            };
            return (from.into(), false);
        };
        let on = on_day(m.at, self.at);
        let says = match m.by {
            Mover::Owner if approved.is_some_and(|at| m.at <= at) => {
                "unchanged since the set-up".into()
            }
            Mover::Owner if self.at.saturating_sub(m.at) < 60_000 => {
                return ("you set it just now".into(), true);
            }
            Mover::Owner => format!("you set it {on}"),
            Mover::Yes if on.starts_with("on ") => format!("your yes {on}"),
            Mover::Yes => format!("your yes, {on}"),
            Mover::Undone => format!("you undid one {on}"),
            Mover::Against => "since you chose otherwise".into(),
            Mover::Assistant => format!("it asks more {on}"),
        };
        (says, false)
    }

    fn area(&mut self, a: Area, open: bool) {
        let spot = Spot::Area(a);
        let l = &self.read.whole;
        let is = l.level(a);
        let mut left = self.sign(&spot, if open { "▾" } else { " " }, grey());
        left.push(Span::styled(a.name(), self.style(&spot, Style::new())));
        let left = fill(left, 3 + AREA);
        let mut left = [left, fill(level(is), LEVEL)].concat();
        let does = match l.limit().filter(|_| a == Area::Money) {
            Some(most) => format!("up to {most} in 30 days, {} spent", l.spent(self.at)),
            None => (self.read.does(a, is)).map_or(String::new(), |o| plain(&o.brief)),
        };
        let its = data::decided(self.read, self.at.saturating_sub(MONTH), Some(a));
        let (who, new) = self.set_by(a);
        let mut right = Vec::new();
        if self.width >= WHO {
            let col = self.width.min(COUNT + 5) - width(&left) - SET;
            let col = match self.width >= COUNT {
                true => col - 28,
                false => col,
            };
            left.push(Span::styled(cut(&does, col - 1), grey()));
            left = fill(left, 3 + AREA + LEVEL + col);
            let style = if new { green() } else { grey() };
            left.push(Span::styled(who.clone(), style));
            if self.width >= COUNT {
                right.push(Span::styled(decisions(its.len()), grey()));
            }
        } else if self.width >= NARROW {
            left.push(Span::styled(does, grey()));
        }
        self.push(ends(left, right, self.width), Some(spot));
        if !open {
            return;
        }
        // What the row has no room for.
        let count = Some(decisions(its.len())).filter(|c| !c.is_empty() && self.width < COUNT);
        let who = (self.width < WHO).then_some(who);
        let more: Vec<_> = who.into_iter().chain(count).collect();
        if !more.is_empty() {
            self.text(&more.join(" · "), 5, grey(), Some(Spot::Area(a)));
        }
        self.within(a, &its);
    }

    /// An open area: its levels, the way to say how to decide there, and what was decided.
    fn within(&mut self, a: Area, its: &[(u64, &Decision)]) {
        self.levels(a);
        let spot = Spot::HowTo(a);
        let style = self.style(&spot, Style::new());
        let lead = vec![self.lead(&spot, 3, 5), Span::styled("✎ ", style)];
        let typed = self.page.words.rules.get(&a);
        let empty = typed.is_none_or(|i| i.is_empty());
        let hint = "Tell the assistant how to decide here";
        self.typed(lead, typed, hint, style, spot);
        if empty && self.width >= WIDE {
            let row = self.out.last_mut().expect("just pushed");
            let more = Span::styled("   a rule in your own words", grey());
            row.line.push_span(more);
        }
        let fold = Fold::More(a);
        let all = self.unfolded(fold) || its.len() <= LATEST + 1;
        let first = if all { its.len() } else { LATEST };
        for (i, (n, d)) in its[..first].iter().enumerate() {
            self.decided_here(*n, d, i == 0);
        }
        if !all {
            let rest = &its[first..];
            let undone = rest.iter().filter(|(_, d)| d.undone_at.is_some()).count();
            let undone = match undone {
                0 => String::new(),
                n => format!(", {n} of them undone by you"),
            };
            let label = format!("▸ {} more{undone}", rest.len());
            self.deed(Spot::Fold(fold), label, "");
        }
    }

    /// The levels of an area, with what each lets the assistant do.
    fn levels(&mut self, a: Area) {
        let offered = self.read.offered.get(&a).map_or(&[][..], |o| o);
        for (i, o) in offered.iter().enumerate() {
            self.one_level(a, i + 1, o);
            if (a, o.level) == (Area::Money, Level::All) {
                let indent = if self.width >= NARROW { 7 + LEVEL } else { 7 };
                let lead = vec![Span::raw(" ".repeat(indent)), Span::raw("✎ ")];
                let typed = Some(&self.page.words.limit);
                let hint = match self.read.whole.limit() {
                    Some(most) => format!("now {most}: type another limit"),
                    None => "type the limit, such as 50 €".to_owned(),
                };
                self.typed(lead, typed, &hint, grey(), Spot::Level(a, o.level));
            }
        }
    }

    /// Something it decided, in its open area.
    fn decided_here(&mut self, n: u64, d: &Decision, first: bool) {
        let spot = Spot::Decision(n);
        const SAYS: &str = "It decided here, ";
        let ago = match age(self.at, d.gone_at) {
            s if s == "0s" => "just now:  ".to_owned(),
            s => format!("{s} ago:  "),
        };
        let lead = match first {
            true => format!("{SAYS}{ago}"),
            false => format!("{}{ago}", " ".repeat(SAYS.len())),
        };
        let what = plain(&d.what);
        let open = self.page.open == Some(Open::Decision(n));
        let more = match (d.undone_at, first && !open) {
            (Some(_), _) => "   you undid it",
            (None, true) if self.width >= WIDE => "   enter to see it or take it back",
            _ => "",
        };
        let cost = d.cost.as_ref().map_or(String::new(), |c| format!(", {c}"));
        let room = self.width.saturating_sub(5 + lead.width() + cost.width());
        let short = cut(&what, room);
        let cut_off = short != what;
        let line = vec![
            self.lead(&spot, 3, 5),
            Span::styled(lead, grey()),
            Span::styled(format!("{short}{cost}"), self.style(&spot, Style::new())),
            Span::styled(more, grey()),
        ];
        self.push(Line::from(fit(line, self.width)), Some(spot.clone()));
        if !open {
            return;
        }
        if cut_off {
            self.text(&what, 7, Style::new(), Some(spot.clone()));
        }
        let why = format!("Why: {}", plain(&d.why));
        self.text(&why, 7, grey(), Some(spot));
        self.about_decision(n, d, 7);
    }

    /// What they told it about how to decide, and what they said yes to.
    fn rules(&mut self) {
        let rules: Vec<_> = self.read.whole.rules_of(None).collect();
        if rules.is_empty() {
            return;
        }
        let spot = Spot::Fold(Fold::Rules);
        let open = self.unfolded(Fold::Rules);
        let mut left = self.sign(&spot, if open { "▾" } else { " " }, grey());
        left.push(Span::styled("Your rules", self.style(&spot, Style::new())));
        let mut left = fill(left, 3 + AREA);
        left.push(Span::styled(rules.len().to_string(), grey()));
        if !open {
            let all: Vec<_> = rules.iter().map(|(_, r)| plain(&r.text)).collect();
            left.push(Span::styled(format!("   {}", all.join(" · ")), grey()));
        }
        self.push(Line::from(fit(left, self.width)), Some(spot));
        if !open {
            return;
        }
        let its = data::decided(self.read, self.at.saturating_sub(MONTH), None);
        for (n, r) in rules {
            let spot = Spot::Rule(n);
            let on = on_day(r.since, self.at);
            let whose = match r.change {
                Some(_) => format!("your yes {on}"),
                None => format!("your words, {}", on.trim_start_matches("on ")),
            };
            let used = its.iter().filter(|(_, d)| d.rule == Some(n)).count();
            let used = match used {
                0 => String::new(),
                _ => format!(" · {} by it", decisions(used)),
            };
            let text = format!("{}: {}", r.area.name(), plain(&r.text));
            let more = format!("{whose}{used}");
            let one = 5 + text.width() + 3 + more.width() <= self.width;
            let style = self.style(&spot, Style::new());
            for (i, t) in super::wrap(&text, self.width.saturating_sub(6))
                .into_iter()
                .enumerate()
            {
                let lead = match i {
                    0 => self.lead(&spot, 3, 5),
                    _ => Span::raw("     "),
                };
                let mut line = vec![lead, Span::styled(t, style)];
                if one {
                    line.push(Span::styled(format!("   {more}"), grey()));
                }
                self.push(line, Some(spot.clone()));
            }
            if !one {
                self.text(&more, 7, grey(), Some(spot));
            }
            if self.page.open == Some(Open::Rule(n)) {
                self.deed_at(Spot::EndRule(n), "Remove this rule".into(), "", 7);
            }
        }
    }

    fn never(&mut self) {
        let never = self.read.whole.changes.iter().filter(|(_, c)| {
            let v = c.verdict.as_ref();
            v.is_some_and(|v| v.said == Said::Never) && levels::here(c)
        });
        let never: Vec<String> = never
            .map(|(_, c)| match &c.what {
                What::Level { area, from, to, .. } => {
                    let way = if to > from { "raising" } else { "lowering" };
                    format!("{way} {} to “{}”", area.name(), to.name())
                }
                What::Rule { area, text, .. } => format!("{}: {}", area.name(), plain(text)),
                What::Stages { .. } | What::Check { .. } => name(c),
            })
            .collect();
        if never.is_empty() {
            return;
        }
        let (n, all) = (never.len(), never.join(" · "));
        self.fold(Fold::Never, "You said never to suggest", Some(n), &all);
        if self.unfolded(Fold::Never) {
            for t in &never {
                self.text(t, 5, Style::new(), None);
            }
        }
    }

    // How work gets done here.

    fn how_work_gets_done(&mut self) {
        self.part = Part::Ways;
        self.part_gap();
        let label = match self.width >= WIDE {
            true => "each step, and what shows that it is done",
            false => "",
        };
        self.band("How work gets done here", bold(), label);
        let stages = &self.read.whole.about.stages;
        let spot = Spot::Steps;
        let all: Vec<_> = stages.iter().map(|x| plain(&x.name)).collect();
        let text = match all.is_empty() {
            true => "nothing agreed yet: each request is only open or closed".to_owned(),
            false => all.join(" → "),
        };
        let style = self.style(&spot, Style::new());
        for (i, l) in super::wrap(&text, self.width.saturating_sub(4))
            .into_iter()
            .enumerate()
        {
            let lead = match i {
                0 => self.lead(&spot, 1, 3),
                _ => Span::raw("   "),
            };
            self.push(vec![lead, Span::styled(l, style)], Some(spot.clone()));
        }
        let longest = all.iter().map(|x| x.width()).max().unwrap_or(0);
        let col = (longest + 6).min(self.width / 3).max(3 + AREA);
        for x in stages.iter().filter(|x| x.group != Group::Waiting) {
            self.step(x, col);
        }
    }

    /// What shows that step `x` is done.
    fn shows(&self, x: &Stage) -> String {
        let l = &self.read.whole;
        if let Some(c) = script::of_step(l, x) {
            return script_does(&c.does);
        }
        match (x.group, x.check.as_deref().and_then(Fact::of)) {
            (Group::Yours, _) => match x.area.filter(|a| l.level(*a) > Level::Ask) {
                Some(a) => format!("you, or it decides by itself ({})", a.name()),
                None => {
                    let all = &l.about.stages;
                    let at = all.iter().position(|y| y.name == x.name);
                    let both = |y: &&Stage| {
                        let one = y.kinds.iter().any(|k| x.kinds.contains(k));
                        y.kinds.is_empty() || x.kinds.is_empty() || one
                    };
                    let later = at.and_then(|i| all[i + 1..].iter().find(both));
                    let press = if later.is_some() { "go on" } else { "close it" };
                    format!("only you: “fine, {press}” on the list")
                }
            },
            (_, Some(Fact::Merged)) => "GitHub says the pull request is merged".into(),
            (_, Some(Fact::Green)) => "GitHub says all checks are green".into(),
            (_, Some(Fact::Closed)) => "GitHub says the issue is closed".into(),
            (_, Some(Fact::Released)) => "the pull request is in the newest release".into(),
            (_, None) => "its session says so".into(),
        }
    }

    fn step(&mut self, x: &Stage, col: usize) {
        let l = &self.read.whole;
        let check = script::of_step(l, x);
        let spot = check.map(|_| Spot::Way(x.name.clone()));
        let behind = self.page.behind.as_ref();
        let open = check.is_some() && behind.is_some_and(|b| b.step.as_ref() == Some(&x.name));
        let shows = self.shows(x);
        let mut left = match &spot {
            Some(spot) => self.sign(spot, if open { "▾" } else { " " }, grey()),
            None => vec![Span::raw("   ")],
        };
        let style = self.style(spot.as_ref().unwrap_or(&Spot::Nowhere), Style::new());
        let narrow = self.width < NARROW;
        let room = if narrow { self.width } else { col - 4 };
        left.push(Span::styled(cut(&plain(&x.name), room), style));
        if !narrow {
            left = fill(left, col);
            left.push(Span::styled(shows.clone(), grey()));
        }
        self.push(Line::from(fit(left, self.width)), spot);
        if narrow {
            self.text(&shows, 5, grey(), None);
        }
        let Some(check) = check.filter(|_| open) else {
            return;
        };
        let open_ones = l.requests.iter().filter(|(_, r)| r.closed_at.is_none());
        let waits: Vec<u64> = open_ones
            .filter(|(n, _)| l.stage(**n).is_some_and(|s| s.name == x.name))
            .map(|(n, _)| *n)
            .collect();
        let passed = l.requests.values();
        let passed = passed.filter(|r| r.passed.contains_key(&x.name)).count();
        let yes = on_day(check.since, self.at);
        let text = format!(
            "{}, your yes {yes} · {passed} passed it, {} at it now",
            super::scripts::lines_of(&check.script),
            waits.len()
        );
        self.text(&text, 5, grey(), None);
        // What its script last said of those that wait for it.
        for n in waits.iter().take(3) {
            let r = &l.requests[n];
            if let Some(w) = r.waiting.get(&x.name) {
                let why = plain(&w.why);
                let why = why.strip_prefix(&format!("{}: ", x.name)).unwrap_or(&why);
                let text = format!("“{}” waits: {why}", plain(&r.title));
                self.text(&text, 5, grey(), None);
            }
        }
        self.deed(Spot::ReadWay(x.name.clone()), "Read the script".into(), "");
        let label = "Take it back: a session's word is enough";
        self.deed(Spot::EndWay(x.name.clone()), label.into(), "");
        let also = self.read.whole.ends_with(&x.name);
        if !also.is_empty() {
            let also = also.iter().map(|n| format!("“{}”", plain(n)));
            let also = also.collect::<Vec<_>>().join(", ");
            let text =
                format!("That also ends the scripts of {also}, which are from an older pooltime.");
            self.text(&text, 7, grey(), None);
        }
    }

    // Its sessions.

    /// The sessions that are the assistant's, and the others of its project.
    fn its_own(&self) -> (Vec<&'a FleetSession>, Vec<&'a FleetSession>) {
        let app = self.app;
        let all = data::sessions(app, self.read);
        let head = app.heads().iter().find(|h| h.id == self.page.list);
        let Some(own) = head.and_then(|h| h.sessions.as_ref()) else {
            return (all, Vec::new());
        };
        let on = |s: &&FleetSession| {
            own.iter().any(|id| s.info.is(id)) || data::works_on(self.read, s).is_some()
        };
        all.into_iter().partition(on)
    }

    fn its_sessions(&mut self) {
        self.part = Part::Sessions;
        let (mut own, others) = self.its_own();
        if own.is_empty() && others.is_empty() {
            return;
        }
        self.part_gap();
        let open = self.unfolded(Fold::Sessions);
        let label = if open && self.width >= NARROW && !own.is_empty() {
            "works on · is · last active"
        } else {
            ""
        };
        self.band("Its sessions", bold(), label);
        let order = |s: &&FleetSession| Is::ALL.iter().position(|x| *x == self.is(s));
        own.sort_by_key(order);
        if own.is_empty() {
            self.text("none now", 3, grey(), None);
        } else if open {
            for s in own {
                self.its_session(s);
            }
        } else {
            let counts: Vec<String> = Is::ALL
                .iter()
                .filter_map(|x| self.counted(*x, &own))
                .collect();
            let spot = Spot::Fold(Fold::Sessions);
            let mut line = self.sign(&spot, "▸", grey());
            let n = own.len().to_string();
            line.push(Span::styled(n, self.style(&spot, Style::new())));
            line.push(Span::styled(format!("   {}", counts.join(" · ")), grey()));
            self.push(Line::from(fit(line, self.width)), Some(spot));
        }
        if !others.is_empty() {
            let (n, more) = (others.len(), "of this project, not the assistant's");
            self.fold(Fold::Beside, "Others", Some(n), more);
            if self.unfolded(Fold::Beside) {
                for s in others {
                    self.its_session(s);
                }
            }
        }
    }

    fn is(&self, s: &FleetSession) -> Is {
        let l = &self.read.whole;
        let asked = |n: u64| l.asked_about(n).iter().any(|(_, q)| q.open());
        is(
            self.read,
            s,
            data::works_on(self.read, s).is_some_and(asked),
        )
    }

    /// The first of its sessions, as they stand there.
    pub(in super::super) fn first_session(&self) -> Option<Spot> {
        let own = self.its_own().0;
        let first = own
            .iter()
            .min_by_key(|s| Is::ALL.iter().position(|x| *x == self.is(s)))?;
        Some(Spot::Session(first.info.session_id.clone()))
    }

    /// `3 ask you`, `1 idle for 3h`.
    fn counted(&self, x: Is, all: &[&FleetSession]) -> Option<String> {
        let its: Vec<_> = all.iter().filter(|s| self.is(s) == x).collect();
        let says = match (x, &its[..]) {
            (_, []) => return None,
            (Is::Asks, [_, _, ..]) => "ask you".to_owned(),
            (Is::Idle, [s]) => match age(self.at, row_age(&s.info)) {
                a if a.is_empty() => "idle".into(),
                a => format!("idle for {a}"),
            },
            _ => x.says().to_owned(),
        };
        Some(format!("{} {says}", its.len()))
    }

    fn its_session(&mut self, s: &FleetSession) {
        let spot = Spot::Session(s.info.session_id.clone());
        let wide = self.width >= WIDE;
        let (is, n) = (self.is(s), data::works_on(self.read, s));
        let on = if wide { ON } else { ON - 4 };
        let title = n.map(|n| plain(&self.read.whole.requests[&n].title));
        let (what, style) = match title {
            Some(t) => (t, Style::new()),
            None => (plain(&summary(s)), grey()),
        };
        let name = self.read.short(&s.info.name);
        let style_of = self.style(&spot, Style::new());
        let narrow = self.width < NARROW;
        let room = if narrow {
            self.width.saturating_sub(24)
        } else {
            NAME - 1
        };
        let mut left = vec![
            self.lead(&spot, 1, 3),
            Span::styled(cut(&name, room), style_of),
        ];
        if !narrow {
            left = fill(left, 3 + NAME);
            left.push(Span::styled(cut(&what, on - 1), style));
        }
        left = fill(left, if narrow { 3 + room + 1 } else { 3 + NAME + on });
        let colour = match is {
            Is::AtWork => Style::new().fg(GREEN),
            Is::Asks => Style::new().fg(AMBER),
            // It should move, and doesn't.
            Is::Idle if n.is_some() => Style::new().fg(RED),
            _ => grey(),
        };
        left.push(Span::styled(is.says(), colour));
        let now =
            is == Is::AtWork && activity_of(&s.info).is_none_or(|k| k == ActivityKind::Active);
        let ago = match now {
            true => "now".to_owned(),
            false => data::ago(self.at, data::active_at(s)),
        };
        let right = vec![Span::styled(ago, grey())];
        self.push(ends(left, right, self.width), Some(spot));
    }
}

/// `a script you approved looks at the shop`, from what was said of it: `It looks at the shop`.
fn script_does(does: &str) -> String {
    let does = plain(does);
    let does = does.strip_prefix("It ").unwrap_or(&does);
    let first = does.split(' ').next().unwrap_or_default();
    // `Looks`, `Checks`: a verb goes on from what it is.
    match first.len() > 3 && first.ends_with('s') && first.is_ascii() {
        true => {
            let (a, rest) = does.split_at(1);
            format!("a script you approved {}{rest}", a.to_lowercase())
        }
        false => format!("a script you approved: {does}"),
    }
}

/// In white where the cursor is on it.
pub(super) fn lit_text(on: bool) -> Style {
    match on {
        true => Style::new().fg(Color::White),
        false => grey(),
    }
}
