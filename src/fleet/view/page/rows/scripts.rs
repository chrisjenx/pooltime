//! A script or other stages that want the owner's yes, in the frame of a change; all of a script over the
//! whole window; and "How work gets done here", where a yes is taken back.

use std::collections::BTreeSet;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::super::super::model::plain;
use super::super::super::ui::{grey, AMBER, RED};
use super::super::levels;
use super::super::script::{beside, shows, successor, text_of, Beside, Had, NoYes, Reader};
use super::super::{data, Fold, Key, Spot};
use super::{bold, ends, fit, green, marked, on_day, width, Builder, Part, NARROW};
use crate::fleet::list::checks::Fact;
use crate::fleet::list::levels::{Change, Level, What};
use crate::fleet::list::reading::{deletes, Outcome};
use crate::fleet::list::{Group, Stage};
use crate::fleet::proto::hides;

/// The column where the rows of a frame say something, after what they are.
const LABEL: usize = 15;

fn amber() -> Style {
    Style::new().fg(AMBER)
}

fn red() -> Style {
    Style::new().fg(RED)
}

fn s(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// `1`, `1 and 4`, `1, 4 and 9`
fn numbers(all: impl IntoIterator<Item = usize>) -> String {
    let all: Vec<_> = all.into_iter().map(|n| n.to_string()).collect();
    match all.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, first)) => format!("{} and {last}", first.join(", ")),
        None => String::new(),
    }
}

/// `line 64 seems to delete`
fn seem_to_delete(lines: &BTreeSet<usize>) -> String {
    const NAMED: usize = 3;
    match lines.len() {
        1 => format!("line {} seems to delete", numbers(lines.iter().copied())),
        n if n <= NAMED => format!("lines {} seem to delete", numbers(lines.iter().copied())),
        n => format!("{n} lines seem to delete"),
    }
}

/// Text in which `…` in backticks is bold, with nothing of the list's own names in it that would be.
fn unmarked(text: &str) -> String {
    plain(text).replace('`', "'").replace("**", "*")
}

/// What a change of a script or of stages is about, for its title.
pub(super) fn name(c: &Change) -> String {
    match &c.what {
        What::Check { name, before, .. } => {
            let name = plain(name);
            match before {
                None => format!("a script checks “{name}”"),
                Some(_) => format!("another script for “{name}”"),
            }
        }
        What::Stages { before, stages } => {
            let new = |a: &[Stage], b: &[Stage]| {
                let its = a.iter().filter(|x| !b.iter().any(|y| y.name == x.name));
                its.count()
            };
            match (new(stages, before), new(before, stages)) {
                (n, 0) if n > 0 && !before.is_empty() => format!("{n} more step{}", s(n)),
                (0, n) if n > 0 => format!("{n} step{} fewer", s(n)),
                _ if before.is_empty() => "the steps".into(),
                _ => "other steps".into(),
            }
        }
        What::Level { .. } | What::Rule { .. } => String::new(),
    }
}

/// What passes `s`, and for what.
fn passes(s: &Stage) -> String {
    let fact = s.check.as_deref().map(|c| (Fact::of(c), c));
    let mut text = match (s.group, fact) {
        (Group::Waiting, _) => "until somebody is on it".to_owned(),
        (Group::Yours, _) => {
            let mut text = "done by your yes on this page".to_owned();
            if let Some(a) = s.area {
                text += &format!(", or by the assistant as far as “{}” lets it", a.name());
            }
            if s.words {
                text += ", or by what you write to a session";
            }
            text
        }
        (_, Some((Some(f), _))) => format!("done when {}", f.does()),
        (_, Some((None, _))) => "done when its script says so".into(),
        (_, None) => "done when a session says so".into(),
    };
    if !s.kinds.is_empty() {
        let kinds: Vec<_> = s.kinds.iter().map(|k| plain(k)).collect();
        text += &format!(", only for {}", kinds.join(", "));
    }
    text
}

impl Builder<'_> {
    /// The choices of the frame of `c`, before the owner's own words.
    pub fn offers(&self, c: &Change) -> [String; 3] {
        let no = match &c.what {
            What::Level { .. } | What::Rule { .. } => levels::SAYS[1].to_owned(),
            What::Check { before: None, .. } => "No, a session's word is enough".into(),
            What::Check { .. } => format!("No, keep {}", self.the_one_before(c)),
            What::Stages { .. } => "No, leave it as it is".into(),
        };
        [levels::SAYS[0].into(), no, levels::SAYS[2].into()]
    }

    /// `the one from 18 December`, which the script of `c` is to take the place of.
    fn the_one_before(&self, c: &Change) -> String {
        let What::Check { name, before, .. } = &c.what else {
            return String::new();
        };
        let now = self.read.whole.about.checks.get(name);
        match now.filter(|now| Some(&now.script) == before.as_ref()) {
            Some(now) => match data::day(now.since, self.at, None).as_str() {
                day @ ("today" | "yesterday") => format!("the one of {day}"),
                day => format!("the one from {day}"),
            },
            None => "the one before".into(),
        }
    }

    /// The open frame of a script: with the script in it where all of that has room, else one row that
    /// leads to it.
    pub(super) fn framed_script(&mut self, key: &Key, c: &Change) {
        let start = self.out.len();
        for (whole, tight) in [(true, false), (false, false), (false, true)] {
            self.out.truncate(start);
            self.page.scripts.whole.replace(None);
            self.tight = tight;
            self.framed_as(key, c, whole);
            self.tight = false;
            if self.out.len() - start <= self.room {
                break;
            }
        }
        self.gap();
    }

    /// What of `c` stands above its choices; `whole`: with the script, or what is new in it. Why there
    /// is no yes yet.
    pub(super) fn script(&mut self, c: &Change, head: &Spot, whole: bool) -> Option<NoYes> {
        let What::Check {
            name,
            does,
            script,
            before,
            ..
        } = &c.what
        else {
            return None;
        };
        let Spot::Question(Key::Change(n)) = head else {
            return None;
        };
        let n = *n;
        let here = || Some(head.clone());
        let next = successor(self.read, n);
        let had = self.page.scripts.had.get(&n).filter(|_| next.is_none());
        let step = unmarked(name);
        let first = match before {
            None => format!(
                "`From now on this script would run by itself` and say when “{step}” is done."
            ),
            Some(_) => format!(
                "`From now on another script would say when “{step}” is done.` Today {} does.",
                self.the_one_before(c)
            ),
        };
        for line in marked(&first, self.width.saturating_sub(1)) {
            self.push(line, here());
        }
        if let Some(h) = had {
            self.gap();
            let text = self.became(h, before.is_some());
            self.text(&text, 0, amber(), here());
        }
        self.gap();
        let plain_ = Style::new();
        self.labelled("Why", vec![(plain(&c.why), plain_)], head);
        if let Some(said) = &c.said {
            let text = format!("You wrote: “{}”", plain(said));
            self.labelled("", vec![(text, plain_)], head);
        }
        self.labelled("What it does", vec![(plain(does), plain_)], head);
        const CAN: &str = "and can do there whatever you can";
        let runs = match self.read.runs_on.as_slice() {
            [] => (
                format!("no machine that is up has the project now, {CAN}"),
                amber(),
            ),
            [one] => (format!("{}, {CAN}", plain(one)), plain_),
            all => {
                let all: Vec<_> = all.iter().map(|m| plain(m)).collect();
                let (last, first) = all.split_last().expect("there are some");
                let text = format!("{} or {last}, {CAN}", first.join(", "));
                (text, plain_)
            }
        };
        self.labelled("Runs on", vec![runs], head);
        let checked = match next {
            // Not beside what is there now.
            Some(_) => vec![("it changed since, see what is new".into(), grey())],
            None => self.checked(c, script),
        };
        let doubt = c.reading.as_ref();
        let doubt = doubt.is_some_and(|r| r.is_of(script) && r.result == Outcome::Doubt);
        let row = self.out.len();
        self.labelled("Checked", checked, head);
        for r in &mut self.out[row..] {
            let tick = r
                .line
                .spans
                .last()
                .and_then(|s| s.content.strip_prefix('✓'));
            if let Some(rest) = tick.map(str::to_owned) {
                r.line.spans.pop();
                r.line.spans.push(Span::styled("✓", green()));
                r.line.spans.push(Span::raw(rest));
            }
        }
        self.gap();

        let red_lines = deletes(script);
        // What they know already: what they had open here, else what has their yes.
        let old = match had {
            Some(h) if !h.same => h.script.as_deref(),
            _ => before.as_deref(),
        };
        let new = old.and_then(|old| beside(old, script));
        let others = new.iter().flatten();
        let others = others.filter(|b| matches!(b, Beside::New(..))).count();
        let new = new.filter(|_| whole);
        let seen = self.page.scripts.was_seen(script);
        let shown = match &new {
            Some(all) => {
                let open_here = had.is_some_and(|h| !h.same && h.script.is_some());
                self.differs(all, &red_lines, open_here, head);
                self.gap();
                let label = format!("Read all of it, {}", self.count(script));
                self.leads_to_script(n, label, None);
                // With what they know of the other it is all of it.
                self.page.scripts.whole.replace(Some(script.clone()));
                true
            }
            None if whole => {
                if next.is_some() {
                    self.text("The script, as you had it open", 0, grey(), here());
                }
                for line in self.numbered(script, &red_lines, next.is_some()) {
                    self.push(line, here());
                }
                self.page.scripts.whole.replace(Some(script.clone()));
                true
            }
            // What they didn't read they needn't now: another is in its place.
            None if next.is_some() => false,
            None => {
                let mut label = format!("Read the script, {}", self.count(script));
                if others > 0 {
                    let is = if others == 1 { "is" } else { "are" };
                    label += &format!(", {others} {is} different");
                }
                // Said above, where the check has a doubt.
                let red_lines = if doubt { BTreeSet::new() } else { red_lines };
                self.leads_to_script(n, label, Some((seen, &red_lines)));
                seen
            }
        };
        if let Some(c) = next.and_then(|n| self.read.whole.changes.get(&n)) {
            let its = text_of(c).unwrap_or_default();
            let lines = beside(script, its).map_or(0, |all| {
                all.iter().filter(|b| matches!(b, Beside::New(..))).count()
            });
            let more = match lines {
                0 => String::new(),
                n => format!(", {n} line{}", s(n)),
            };
            let spot = Spot::New(n);
            let text = Span::styled(
                format!("▸ See what is new{more}"),
                self.style(&spot, Style::new()),
            );
            self.push(vec![self.lead(&spot, 0, 2), text], Some(spot));
        }
        self.gap();
        self.wrote(n, c, before.is_some());
        match next.and_then(|n| self.read.whole.changes.get(&n)) {
            Some(c) => Some(NoYes::Changed(c.at)),
            None if !shows(script) => Some(NoYes::Hidden),
            None if !shown => Some(NoYes::Unseen),
            None if c.is_being_read(self.at) => Some(NoYes::BeingRead),
            None => None,
        }
    }

    /// What became of what they had before them.
    fn became(&self, h: &Had, before: bool) -> String {
        let clock = data::clock(h.at, None);
        let runs = match before {
            true => "The one before runs on.",
            false => "Nothing runs.",
        };
        match (h.yes, h.same) {
            (true, false) => {
                format!("Not approved: it changed at {clock}. {runs}")
            }
            (true, true) => {
                format!("Not approved: see what the check found meanwhile. {runs}")
            }
            (false, _) => format!("Changed at {clock}."),
        }
    }

    fn count(&self, script: &str) -> String {
        let n = script.lines().count();
        format!("{n} line{}", s(n))
    }

    /// Under `label`, one or more things, each on lines of its own.
    fn labelled(&mut self, label: &str, all: Vec<(String, Style)>, head: &Spot) {
        let narrow = self.width < NARROW;
        let indent = if narrow { 2 } else { LABEL };
        let first = self.out.len();
        if narrow && !label.is_empty() {
            self.text(label, 0, grey(), Some(head.clone()));
        }
        for (text, style) in all {
            self.text(&text, indent, style, Some(head.clone()));
        }
        if let Some(r) = self.out.get_mut(first).filter(|_| !narrow) {
            r.line.spans[0] = Span::styled(format!("{label:<LABEL$}"), grey());
        }
    }

    /// What the automatic check said of just this script: never more than it did.
    fn checked(&self, c: &Change, script: &str) -> Vec<(String, Style)> {
        let its = c.reading.as_ref().filter(|r| r.is_of(script));
        let Some(r) = its else {
            return vec![match c.is_being_read(self.at) {
                true => ("not yet, it is being read".into(), grey()),
                false => ("No. Nothing has checked this script.".into(), amber()),
            }];
        };
        match r.result {
            Outcome::Clear => vec![(
                "✓ An automatic check read it and found nothing dangerous.".into(),
                Style::new(),
            )],
            Outcome::None if r.told_nothing() => vec![(format!("No. {}", plain(&r.says)), amber())],
            Outcome::None => vec![("No. Nothing has checked this script.".into(), amber())],
            Outcome::Doubt => {
                let one = |(i, f): (usize, &crate::fleet::list::reading::Found)| {
                    let says = plain(&f.says);
                    let says = says.trim_end_matches('.');
                    let says = match (f.lines.as_slice(), says.strip_prefix("It ")) {
                        ([one], Some(rest)) => format!("line {one} {rest}"),
                        (lines, _) => {
                            let mut chars = says.chars();
                            let first = chars.next().map(|c| c.to_lowercase().to_string());
                            let says = format!("{}{}", first.unwrap_or_default(), chars.as_str());
                            match lines.len() {
                                0 => says,
                                n => {
                                    let lines = numbers(lines.iter().copied());
                                    format!("{says} (line{} {lines})", s(n))
                                }
                            }
                        }
                    };
                    let lead = match i {
                        0 => "An automatic check has a doubt: ",
                        _ => "and: ",
                    };
                    (format!("{lead}{says}."), amber())
                };
                match r.found.is_empty() {
                    true => vec![(
                        format!("An automatic check has a doubt: {}", plain(&r.says)),
                        amber(),
                    )],
                    false => r.found.iter().enumerate().map(one).collect(),
                }
            }
        }
    }

    /// The row that opens all of the script of change `n`; with whether it was seen, and what deletes.
    fn leads_to_script(&mut self, n: u64, label: String, more: Option<(bool, &BTreeSet<usize>)>) {
        let spot = Spot::Script(n);
        let mut line = vec![
            self.lead(&spot, 0, 2),
            Span::styled(format!("▸ {label}"), self.style(&spot, Style::new())),
        ];
        if let Some((seen, red_lines)) = more {
            if seen {
                line.push(Span::styled("   ✓", green()));
                line.push(Span::styled(" seen", grey()));
            }
            if !red_lines.is_empty() {
                let text = Span::styled(format!("   {}", seem_to_delete(red_lines)), red());
                if width(&line) + text.width() <= self.width {
                    line.push(text);
                } else {
                    self.push(line, Some(spot.clone()));
                    line = vec![Span::raw(" "), text];
                }
            }
        }
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    /// A line of a script behind its number and `sign`, over as many rows as it needs: nothing of it is
    /// out of sight.
    fn code(
        &self,
        number: usize,
        sign: &str,
        text: &str,
        style: Style,
        after: Vec<Span<'static>>,
    ) -> Vec<Line<'static>> {
        let lead = format!("{number:>4}  {sign}");
        let indent = lead.chars().count();
        let room = self.width.saturating_sub(indent + 1).max(1);
        // Others don't get here ([`shows`]), or there is no yes.
        let one = |c: char| if c.is_control() { '?' } else { c };
        let chars: Vec<char> = text.replace('\t', "    ").chars().map(one).collect();
        let mut rows: Vec<String> = chars.chunks(room).map(|c| c.iter().collect()).collect();
        if rows.is_empty() {
            rows.push(String::new());
        }
        let mut out: Vec<Vec<Span>> = (rows.into_iter().enumerate())
            .map(|(i, text)| {
                let lead = match i {
                    0 => lead.clone(),
                    _ => " ".repeat(indent),
                };
                vec![Span::styled(lead, grey()), Span::styled(text, style)]
            })
            .collect();
        let last = out.last_mut().expect("there is one");
        if width(last) + width(&after) < self.width {
            last.extend(after);
        } else if !after.is_empty() {
            out.push([vec![Span::raw(" ".repeat(indent))], after].concat());
        }
        out.into_iter().map(Line::from).collect()
    }

    /// All lines of `script` with their numbers; those in `red_lines` seem to delete.
    fn numbered(&self, script: &str, red_lines: &BTreeSet<usize>, old: bool) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        for (i, l) in script.lines().enumerate() {
            let (style, after) = match (red_lines.contains(&(i + 1)), old) {
                (true, _) => (red(), vec![Span::styled("   ‹ seems to delete", red())]),
                (false, true) => (grey(), Vec::new()),
                (false, false) => (Style::new(), Vec::new()),
            };
            out.extend(self.code(i + 1, "", l, style, after));
        }
        out
    }

    /// The lines that are other than in what they know, and each that seems to delete.
    fn differs(&mut self, all: &[Beside], red_lines: &BTreeSet<usize>, open: bool, head: &Spot) {
        let new = all.iter().filter(|b| matches!(b, Beside::New(..))).count();
        let gone = all.iter().filter(|b| matches!(b, Beside::Gone(..))).count();
        let of = all.len() - gone;
        let text = match (new, gone) {
            (0, 0) => "The script is the same as before".into(),
            _ if open => "What is different from what you had open".into(),
            (0, n) => format!("{n} line{} of it would be gone, the rest stays", s(n)),
            (1, _) => format!("1 of its {of} lines is different"),
            (n, _) => format!("{n} of its {of} lines are different"),
        };
        self.text(&text, 0, grey(), Some(head.clone()));
        let deletes = || Span::styled("   ‹ seems to delete", red());
        for b in all {
            let lines = match b {
                Beside::Gone(n, t) => self.code(*n, "- ", t, grey(), Vec::new()),
                Beside::New(n, t) if red_lines.contains(n) => {
                    self.code(*n, "+ ", t, red(), vec![deletes()])
                }
                Beside::New(n, t) => self.code(*n, "+ ", t, bold(), Vec::new()),
                Beside::Same(n, t) if red_lines.contains(n) => {
                    let after = vec![deletes(), Span::styled(", as before", grey())];
                    self.code(*n, "  ", t, red(), after)
                }
                Beside::Same(..) => continue,
            };
            for l in lines {
                self.push(l, Some(head.clone()));
            }
        }
    }

    /// Who vouches for what, and what else may be of interest: on a press.
    fn wrote(&mut self, n: u64, c: &Change, before: bool) {
        let spot = Spot::Wrote(n);
        let open = self.unfolded(Fold::Wrote);
        let sign = if open { "▾" } else { "▸" };
        let what = if before {
            "Who changed it"
        } else {
            "Who wrote it"
        };
        let text = Span::styled(format!("{sign} {what}"), self.style(&spot, Style::new()));
        self.push(vec![self.lead(&spot, 0, 2), text], Some(spot));
        if !open {
            return;
        }
        let who = match &c.by {
            // It is the assistant that says so.
            Some(w) => {
                let name = self.read.short(&w.name).replace(hides, "");
                format!("The assistant says that the session “{name}”")
            }
            None => "The assistant".into(),
        };
        for text in [
            format!("{who} wrote it, and “Why” and “What it does”."),
            "If it starts a file of the project, that file can change without asking you.".into(),
            "You can take a yes back at any time, under “How work gets done here”.".into(),
        ] {
            self.text(&text, 4, Style::new(), None);
        }
    }

    // Other stages.

    /// The whole way before and after, and each step that is other then.
    pub(super) fn other_stages(&mut self, c: &Change, head: &Spot) {
        let What::Stages { before, stages } = &c.what else {
            return;
        };
        let there = |all: &[Stage], name: &str| all.iter().any(|x| x.name == name);
        let common = |a: &[Stage], b: &[Stage]| -> Vec<String> {
            let its = a.iter().filter(|x| there(b, &x.name));
            its.map(|x| x.name.clone()).collect()
        };
        let (was, is) = (common(before, stages), common(stages, before));
        // What it comes after among those that stay.
        let after = |all: &[String], name: &str| {
            let at = all.iter().position(|x| x == name)?;
            Some(at.checked_sub(1).map(|i| all[i].clone()))
        };
        let moved = |name: &str| after(&was, name) != after(&is, name);
        let way = |all: &[Stage], other: Option<&[Stage]>| {
            let one = |x: &Stage| {
                let new = other.is_some_and(|o| !there(o, &x.name) || moved(&x.name));
                match new {
                    true => format!("`{}`", unmarked(&x.name)),
                    false => unmarked(&x.name),
                }
            };
            let all: Vec<_> = all.iter().map(one).collect();
            match all.is_empty() {
                true => "nothing yet: each request is only open or closed".into(),
                false => all.join(" → "),
            }
        };
        self.way("Today", &way(before, None), head);
        self.way("From now on", &way(stages, Some(before)), head);
        let mut lines = Vec::new();
        for x in stages {
            let old = before.iter().find(|y| y.name == x.name);
            let name = plain(&x.name);
            let place = match after(&is, &x.name).flatten() {
                _ if old.is_none() || !moved(&x.name) => String::new(),
                Some(a) => format!("comes after {} now, ", plain(&a)),
                None => "comes first now, ".into(),
            };
            let was = old.map_or(x.group, |o| o.group);
            let lost = match (was, x.group) {
                (Group::Yours, now) if now != Group::Yours => Some("no longer needs your yes, "),
                _ if old.is_some_and(|o| o.check.is_some()) && x.check.is_none() => {
                    Some("no longer checked, ")
                }
                _ => None,
            };
            let counts = match x.group {
                Group::Done if was != x.group => "counts as done then, ",
                Group::Moving if was != x.group => "counts as in work then, ",
                _ => "",
            };
            let place = place + counts;
            match lost {
                Some(lost) => {
                    let text = format!("{name}: {place}{lost}{}", passes(x));
                    lines.push((text, amber()));
                }
                None if old != Some(x) || !place.is_empty() => {
                    lines.push((format!("{name}: {place}{}", passes(x)), Style::new()));
                }
                None => {}
            }
        }
        for x in before.iter().filter(|x| !there(stages, &x.name)) {
            let (with, style) = match (x.group, &x.check) {
                (Group::Yours, _) => (", and with it your yes", amber()),
                (_, Some(_)) => (", and with it its check", amber()),
                _ => ("", Style::new()),
            };
            lines.push((format!("{}: goes away{with}", plain(&x.name)), style));
        }
        self.labelled("", lines, head);
        self.gap();
        self.labelled("Why", vec![(plain(&c.why), Style::new())], head);
        if let Some(said) = &c.said {
            let text = format!("You wrote: “{}”", plain(said));
            self.labelled("", vec![(text, Style::new())], head);
        }
        let requests = self.read.whole.requests.values();
        let open = requests.filter(|r| r.parent.is_none() && r.closed_at.is_none());
        let open = open.count();
        if open > 0 {
            self.gap();
            let get = if open == 1 { "gets" } else { "get" };
            let text = format!(
                "{open} open request{} {get} these steps, where they fit.",
                s(open)
            );
            self.text(&text, 0, grey(), Some(head.clone()));
        }
    }

    /// Steps in their order, those in backticks bold, after `label`.
    fn way(&mut self, label: &str, way: &str, head: &Spot) {
        let narrow = self.width < NARROW;
        let indent = if narrow { 2 } else { LABEL };
        if narrow {
            self.text(label, 0, grey(), Some(head.clone()));
        }
        let rows = marked(way, self.width.saturating_sub(indent + 1));
        for (i, row) in rows.into_iter().enumerate() {
            let lead = match i {
                0 if !narrow => format!("{label:<LABEL$}"),
                _ => " ".repeat(indent),
            };
            let line = [vec![Span::styled(lead, grey())], row].concat();
            self.push(line, Some(head.clone()));
        }
    }

    // After the yes.

    /// What holds after their yes to `c`, and what taking it back means.
    pub(super) fn holds_now(&self, c: &Change, when: &str) -> Vec<String> {
        match &c.what {
            What::Check { name, .. } => {
                let does = format!("“{}” is done when the script says so.", plain(name));
                vec![when.to_owned(), does]
            }
            What::Stages { stages, .. } => {
                let names: Vec<_> = stages.iter().map(|x| plain(&x.name)).collect();
                vec![when.to_owned(), names.join(" → ")]
            }
            What::Level { .. } | What::Rule { .. } => Vec::new(),
        }
    }

    pub(super) fn back(&self, c: &Change, held: bool) -> String {
        match &c.what {
            What::Check {
                before: Some(_), ..
            } if held => format!("keep {}", self.the_one_before(c)),
            What::Check { .. } => "a session's word is enough".into(),
            _ => "the steps before".into(),
        }
    }

    /// What they said yes to since they were last here.
    pub(super) fn agreed(&mut self, c: &Change, at: u64, holds: bool) {
        let mut why = format!("your yes, {}", data::clock(at, None));
        if !holds {
            why += ", changed again since";
        }
        let title = match self.width < NARROW {
            true => name(c),
            false => format!("How work gets done: {}", name(c)),
        };
        let left = vec![
            Span::raw(" ⇄ "),
            Span::raw(title),
            Span::styled(format!("   {why}"), grey()),
        ];
        let right = self.who("", Some(at));
        self.push(ends(left, right, self.width), None);
    }

    // How work gets done here.

    /// The line that leads there.
    pub(super) fn leads_to_ways(&mut self) {
        let l = &self.read.whole.about;
        if l.stages.is_empty() {
            return;
        }
        self.begins();
        let spot = Spot::Ways;
        let mut line = self.sign(&spot, "▸", grey());
        let title = Span::styled("How work gets done here", self.style(&spot, grey()));
        line.push(title);
        let (steps, scripts) = (l.stages.len(), l.checks.len());
        let scripts = match scripts {
            0 => String::new(),
            n => format!(", {n} script{}", s(n)),
        };
        let more = format!("   {steps} step{}{scripts}", s(steps));
        line.push(Span::styled(more, grey()));
        self.push(Line::from(fit(line, self.width)), Some(spot));
    }

    pub(super) fn how_work_gets_done(&mut self) {
        self.part = Part::Decides;
        self.heading(Line::styled("How work gets done here", bold()));
        self.gap();
        let stages = &self.read.whole.about.stages;
        let all: Vec<_> = stages.iter().map(|x| plain(&x.name)).collect();
        self.text(&all.join(" → "), 3, Style::new(), None);
        self.gap();
        let longest = stages.iter().map(|x| plain(&x.name).chars().count()).max();
        let col = (longest.unwrap_or(0) + 6).min(self.width / 3).max(12);
        for x in stages.iter().filter(|x| x.group != Group::Waiting) {
            self.step(x, col);
        }
    }

    fn step(&mut self, x: &Stage, col: usize) {
        self.begins();
        let l = &self.read.whole;
        let check = l
            .about
            .checks
            .get(&x.name)
            .filter(|_| x.check.as_ref() == Some(&x.name));
        let spot = check.map(|_| Spot::Way(x.name.clone()));
        let behind = self.page.behind.as_ref();
        let open = check.is_some() && behind.is_some_and(|b| b.step.as_ref() == Some(&x.name));
        let what = match (check, x.group) {
            (Some(c), _) => format!(
                "a script, {}   your yes {}",
                self.count(&c.script),
                on_day(c.since, self.at)
            ),
            (None, Group::Yours) => match x.area.filter(|a| l.level(*a) > Level::Ask) {
                Some(a) => format!("you say so, or it decides ({})", a.name()),
                None => "you say so".into(),
            },
            (None, _) => match x.check.as_deref().and_then(Fact::of) {
                Some(f) => f.does().to_owned(),
                None => "a session says so".into(),
            },
        };
        let open_ones = l.requests.iter().filter(|(_, r)| r.closed_at.is_none());
        let waits: Vec<u64> = open_ones
            .filter(|(n, _)| l.stage(**n).is_some_and(|s| s.name == x.name))
            .map(|(n, _)| *n)
            .collect();
        let passed = l.requests.values();
        let passed = passed.filter(|r| r.passed.contains_key(&x.name)).count();
        let mut counts = Vec::new();
        if passed > 0 {
            counts.push(format!("{passed} passed"));
        }
        match waits.len() {
            0 => {}
            1 => counts.push("1 waits".into()),
            n => counts.push(format!("{n} wait")),
        }
        if open {
            self.gap();
        }
        let nowhere = Spot::Nowhere;
        let sign = if open { "▾" } else { " " };
        let mut left = match &spot {
            Some(spot) => self.sign(spot, sign, Style::new()),
            None => vec![Span::raw("   ")],
        };
        let style = if open { bold() } else { Style::new() };
        let style = self.style(spot.as_ref().unwrap_or(&nowhere), style);
        let narrow = self.width < NARROW;
        let room = if narrow { self.width } else { col - 4 };
        left.push(Span::styled(super::cut(&plain(&x.name), room), style));
        let gap = col.saturating_sub(width(&left));
        left.push(Span::raw(" ".repeat(gap)));
        if !narrow {
            left.push(Span::styled(what.clone(), grey()));
        }
        let right = vec![Span::styled(counts.join(" · "), grey())];
        self.push(ends(left, right, self.width), spot);
        if narrow {
            self.text(&what.replace("   ", ", "), 5, grey(), None);
        }
        if !open {
            return;
        }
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
        self.gap();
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
        self.gap();
    }

    /// The rows of a script that has the whole window, and how many of them are the script's.
    pub fn all_of_script(&self, r: &Reader) -> (Vec<Line<'static>>, usize) {
        let mut rows = self.numbered(&r.script, &deletes(&r.script), false);
        let its = rows.len();
        rows.push(Line::default());
        rows.push(Line::styled("That was all of it.", grey()));
        (rows, its)
    }
}
