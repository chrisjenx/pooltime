//! The rows of the page that an assistant proposes when it is set up: how work gets done, how much it
//! decides, what it found and which sessions it watches.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::super::model::{plain, wrap};
use super::super::super::news;
use super::super::super::ui::{grey, AMBER, GREEN};
use super::super::setup::{said_of, How, Pick, Proposed};
use super::super::{Fold, Spot};
use super::decides::{fill, level, AREA, LEVEL};
use super::{bold, ends, link_of, width, Builder, Row};
use crate::fleet::list::checks::Fact;
use crate::fleet::list::levels::{Area, Level};
use crate::fleet::list::setup::{names_the_owner, Seen};
use crate::fleet::list::{Group, Stage};

/// Where the text beside a level begins, and what it needs.
const TEXT: usize = 2 + AREA + LEVEL;
const WIDE: usize = TEXT + 52;
/// The most columns of the frame around an area's levels.
const FRAME: usize = 104;

/// From then on it is said that reading takes longer than usual, in milliseconds.
const LONG: u64 = 10 * 60 * 1000;

/// What has to have been in view before a yes counts: the row it is in, and what it says.
type Facts = Vec<(usize, String)>;

impl Row {
    pub(in super::super) fn plain(line: Line<'static>) -> Row {
        Row {
            line,
            spot: None,
            part: super::Part::Questions,
            group: 0,
            cursor: None,
            seen: None,
            heads: false,
        }
    }

    fn text(&self) -> String {
        self.line.spans.iter().map(|s| s.content.as_ref()).collect()
    }
}

/// What the assistant says of a level comes after a `because` of the page's own.
fn because(why: &str) -> String {
    let why = plain(why);
    let rest = why.get(..8).filter(|b| b.eq_ignore_ascii_case("because "));
    let why = rest.map_or(&why[..], |b| &why[b.len()..]);
    why.trim_end_matches('.').trim().to_owned()
}

/// What of a stage its name may not say: that only the owner passes it, or for what it is.
fn beside(s: &Stage) -> String {
    let mut out = Vec::new();
    if !s.kinds.is_empty() {
        let kinds: Vec<_> = s.kinds.iter().map(|k| plain(k)).collect();
        out.push(format!("only {}", kinds.join(", ")));
    }
    // `your look` says whose it is, where that is so.
    let name = s.name.to_lowercase();
    let mut whose: Vec<String> = Vec::new();
    match s.group {
        Group::Yours if name.starts_with("your ") => {}
        Group::Yours => whose.push("you".into()),
        _ if names_the_owner(&name) => whose.push("passes without you".into()),
        _ => {}
    }
    if s.words {
        whose.push("also by what you write".into());
    }
    whose.extend(s.area.map(|a| format!("unless “{}” lets it", a.name())));
    out.extend(Some(whose.join(", ")).filter(|t| !t.is_empty()));
    match out.is_empty() {
        true => String::new(),
        false => format!(" ({})", out.join("; ")),
    }
}

/// What of the stages something checks, in the page's words: the names are the assistant's, and can say
/// that of any.
fn checked(all: &[Stage]) -> String {
    let what = |s: &Stage| {
        Some(match Fact::of(s.check.as_deref()?) {
            Some(Fact::Green) => "checks green",
            Some(Fact::Merged) => "merged",
            Some(Fact::Closed) => "issue closed",
            Some(Fact::Released) => "released",
            None => "a script of yours",
        })
    };
    let mut checks: Vec<&str> = all.iter().filter_map(what).collect();
    checks.dedup();
    let word = all
        .iter()
        .any(|s| s.group != Group::Yours && s.check.is_none());
    let yours = all.iter().any(|s| s.group == Group::Yours);
    let rest = match (word, yours) {
        (true, true) => "a session's word, or yours",
        (true, false) => "a session's word",
        (false, true) => "your word",
        (false, false) => "",
    };
    match (checks.is_empty(), rest.is_empty()) {
        (true, _) => format!("nothing is checked on GitHub: it takes {rest}"),
        (_, true) => format!("checked on GitHub: {}", checks.join(", ")),
        _ => format!("checked on GitHub: {}; else {rest}", checks.join(", ")),
    }
}

impl Builder<'_> {
    fn is_wide(&self) -> bool {
        self.width >= WIDE
    }

    /// The page; and what of it has to be read.
    pub(in super::super) fn setup_page(mut self, its: &Proposed) -> (Vec<Row>, Facts) {
        self.whole_page(its, false);
        // What stands under the level with the cursor must not decide it.
        let most = its.levels.iter().map(|p| self.under(p).len()).max();
        let on = its.levels.iter().find(|p| self.on(&Spot::Area(p.area)));
        let now = on.map_or(0, |p| self.under(p).len());
        let need = match self.is_wide() {
            true => self.out.len(),
            false => self.out.len() - now + most.unwrap_or(0),
        };
        if need > self.room {
            self.out.clear();
            self.whole_page(its, true);
        }
        let facts = self.facts(its);
        (self.out, facts)
    }

    fn facts(&self, its: &Proposed) -> Facts {
        // An area with its level: two rows where the window is narrow.
        let rows = 1 + usize::from(self.width < TEXT);
        let first = |p: &Pick| {
            let spot = Some(Spot::Area(p.area));
            self.out.iter().position(|r| r.spot == spot)
        };
        let levels = its.levels.iter().filter_map(first);
        let levels = levels.flat_map(|i| i..i + rows);
        let over = self.out.iter().position(|r| r.spot.is_some());
        // How work gets done stands over the first level, with the heading of those.
        let all = (0..over.unwrap_or(0)).chain(levels);
        let fact = |i: usize| {
            let row = &self.out[i];
            let text = row.text().trim_start_matches('❯').trim().to_owned();
            // One that is cut is never in view.
            let cut = row.line.width() > self.margin();
            (if cut { usize::MAX } else { i }, text)
        };
        all.map(fact).filter(|(_, t)| !t.is_empty()).collect()
    }

    /// One column of the margin may be used, where there is one.
    fn margin(&self) -> usize {
        self.width + usize::from(self.width >= 76)
    }

    fn whole_page(&mut self, its: &Proposed, folds: bool) {
        self.stages(its);
        self.gap();
        let from = "when two of these apply, the stricter counts";
        self.titled("How much it decides by itself", from);
        for p in &its.levels {
            self.pick(p);
        }
        self.gap();
        self.found(its, folds);
        if !folds {
            self.gap();
        }
        self.watched(&its.sessions, folds);
        while self.out.last().is_some_and(|r| r.line.width() == 0) {
            self.out.pop();
        }
    }

    /// A heading, with `says` at its end; what has no room there, for under it.
    fn heads(&mut self, title: &str, says: &str) -> Option<String> {
        self.begins();
        let left = vec![Span::styled(title.to_owned(), bold())];
        let says = plain(says);
        let fits = title.width() + 3 + says.width() <= self.width;
        let right = Span::styled(if fits { says.clone() } else { String::new() }, grey());
        self.push(ends(left, vec![right], self.width), None);
        (!fits).then_some(says)
    }

    fn titled(&mut self, title: &str, says: &str) {
        if let Some(says) = self.heads(title, says) {
            self.text(&says, 2, grey(), None);
        }
    }

    fn stages(&mut self, its: &Proposed) {
        let how = self.heads("How work gets done here", &its.how);
        let mut line = vec![Span::raw("  ")];
        let last = its.stages.len().saturating_sub(1);
        // This is best read in one row.
        let most = self.margin();
        for (i, s) in its.stages.iter().enumerate() {
            let (name, more) = (plain(&s.name), beside(s));
            let arrow = if i < last { " →" } else { "" };
            let need = name.width() + more.width() + arrow.width() + 1;
            if width(&line) > 2 && width(&line) + need > most {
                self.push(std::mem::take(&mut line), None);
                line.push(Span::raw("  "));
            }
            if width(&line) > 2 {
                line.push(Span::raw(" "));
            }
            // One that is longer than a row goes on in the next.
            let room = self.width.saturating_sub(4).max(1);
            if need > room {
                for part in wrap(&format!("{name}{more}{arrow}"), room) {
                    self.push(vec![Span::raw("  "), Span::raw(part)], None);
                }
                line = vec![Span::raw("  ")];
                continue;
            }
            line.push(Span::raw(name));
            line.push(Span::styled(more, grey()));
            line.push(Span::raw(arrow));
        }
        if width(&line) > 2 {
            self.push(line, None);
        }
        if let Some(how) = how {
            self.text(&how, 2, grey(), None);
        }
        self.text(&checked(&its.stages), 2, grey(), None);
    }

    /// Why an area is at its level, in the page's words.
    fn why(&self, p: &Pick) -> String {
        match self.page.level_now(p) {
            (_, true) => format!("you changed it here, from “{}”", p.level.name()),
            _ if p.kept => "as you set it before".into(),
            _ if p.why.is_empty() => String::new(),
            _ => format!("because {}", because(&p.why)),
        }
    }

    /// The higher level that it suggests, while it isn't at that.
    fn suggests(&self, p: &Pick) -> Option<Level> {
        let is = self.page.level_now(p).0;
        p.suggests.as_ref().map(|s| s.level).filter(|l| *l > is)
    }

    fn does(&self, a: Area, l: Level) -> String {
        plain(self.read.does(a, l).map_or("", |o| &o.brief))
    }

    /// What stands under an area: beside a wide window's levels only why, else all about it.
    fn under(&self, p: &Pick) -> Vec<Row> {
        let mut b = Builder::new(
            self.app,
            self.page,
            self.read,
            (self.width, self.room, self.height),
            self.now,
            self.at,
        );
        let why = self.why(p);
        let spot = || Some(Spot::Area(p.area));
        if self.is_wide() {
            b.text(&why, TEXT, grey(), spot());
        } else {
            let does = self.does(p.area, self.page.level_now(p).0);
            b.text(&does, 4, grey(), spot());
            b.text(&why, 4, grey(), spot());
        }
        b.out
            .retain(|r| r.line.width() > 0 && !r.text().trim().is_empty());
        b.out
    }

    fn pick(&mut self, p: &Pick) {
        let spot = Spot::Area(p.area);
        let is = self.page.level_now(p).0;
        let name = Span::styled(p.area.name(), self.style(&spot, Style::new()));
        let mut left = vec![self.lead(&spot, 0, 2), name];
        if self.width < TEXT {
            self.push(left, Some(spot.clone()));
            left = vec![Span::raw("    ")];
            left.extend(level(is));
        } else {
            left = [fill(left, 2 + AREA), fill(level(is), LEVEL)].concat();
        }
        if self.is_wide() {
            left.push(Span::styled(self.does(p.area, is), grey()));
        }
        // What there is no room for stands under the area.
        let beside = match (self.page.level_now(p).1, self.suggests(p)) {
            (true, _) if !self.is_wide() && !self.on(&spot) => "you changed it".to_owned(),
            (changed, Some(l)) if self.is_wide() || !changed => {
                format!("✦ it suggests “{}”", l.name())
            }
            _ => String::new(),
        };
        let gap = match (self.is_wide(), self.width < TEXT) {
            (true, _) => 3,
            (_, true) => 2,
            _ => 0,
        };
        if !beside.is_empty() && width(&left) + gap + beside.width() <= self.width {
            let text = format!("{}{beside}", " ".repeat(gap));
            left.push(Span::styled(text, grey()));
        }
        self.push(left, Some(spot.clone()));
        if self.is_wide() || self.on(&spot) {
            let under = self.under(p);
            self.out.extend(under);
        }
    }

    /// The heading of a part, or the row that unfolds it. Whether its rows follow.
    fn part(&mut self, f: Fold, name: &str, count: String, says: &str, folds: bool) -> bool {
        if !folds {
            self.titled(name, says);
            return true;
        }
        self.begins();
        let spot = Spot::Fold(f);
        let open = self.unfolded(f);
        let sign = if open { "▾ " } else { "▸ " };
        let left = vec![
            self.lead(&spot, 0, 2),
            Span::styled(format!("{sign}{name}"), self.style(&spot, Style::new())),
        ];
        let right = vec![Span::styled(count, grey())];
        self.push(ends(left, right, self.width), Some(spot));
        open
    }

    fn found(&mut self, its: &Proposed, folds: bool) {
        if its.found.is_empty() {
            return;
        }
        let name = "Found, and put on your list";
        let count = its.found.len().to_string();
        if !self.part(Fold::Found, name, count, &its.from, folds) {
            return;
        }
        // What unfolds comes into view with its row.
        let spot = folds.then_some(Spot::Fold(Fold::Found));
        let indent = if folds { 4 } else { 2 };
        let number = |l: &Option<String>| {
            let n = l.as_deref().and_then(link_of).map(|(_, n)| format!("#{n}"));
            n.unwrap_or_default()
        };
        let col = its.found.iter().map(|f| number(&f.link).width()).max();
        let col = indent + col.filter(|c| *c > 0).map_or(0, |c| c + 2);
        let longest = its.found.iter().map(|f| f.title.width()).max();
        let beside = col + longest.unwrap_or(0) + 3;
        let words = its.found.iter().map(|f| plain(&f.words).width()).max();
        // All of them in one way.
        let one = beside + words.unwrap_or(0) <= self.width;
        for f in &its.found {
            let (title, words) = (plain(&f.title), plain(&f.words));
            let lead = format!("{}{}", " ".repeat(indent), number(&f.link));
            let lead = fill(vec![Span::styled(lead, grey())], col);
            if one {
                let left = fill([lead, vec![Span::raw(title)]].concat(), beside);
                let line = [left, vec![Span::styled(words, grey())]].concat();
                self.push(line, spot.clone());
                continue;
            }
            let room = self.width.saturating_sub(col).max(1);
            for (i, t) in wrap(&title, room).into_iter().enumerate() {
                let lead = match i {
                    0 => lead.clone(),
                    _ => vec![Span::raw(" ".repeat(col))],
                };
                self.push([lead, vec![Span::raw(t)]].concat(), spot.clone());
            }
            if words != title {
                self.text(&words, col, grey(), spot.clone());
            }
        }
        if folds && !its.from.is_empty() {
            self.text(&plain(&its.from), indent, grey(), spot);
        }
    }

    fn watched(&mut self, all: &[Seen], folds: bool) {
        if all.is_empty() {
            return;
        }
        let (watched, left): (Vec<_>, Vec<_>) = all.iter().partition(|s| s.watch);
        let counts = [(watched.len(), "watched"), (left.len(), "left alone")];
        let counts = counts.iter().filter(|(n, _)| *n > 0);
        let counts: Vec<_> = counts.map(|(n, what)| format!("{n} {what}")).collect();
        let name = "Your sessions stay yours";
        if !self.part(Fold::Sessions, name, counts.join(", "), "", folds) {
            return;
        }
        let spot = folds.then_some(Spot::Fold(Fold::Sessions));
        let indent = if folds { 4 } else { 2 };
        let says = "what they ask you comes on its list too";
        self.named("It watches", &watched, Some(says), indent, &spot);
        self.named("Leaves alone", &left, None, indent, &spot);
    }

    /// Sessions by their names, with what is said of all of them at the end; else of each, behind it.
    fn named(
        &mut self,
        label: &str,
        its: &[&Seen],
        says: Option<&str>,
        indent: usize,
        spot: &Option<Spot>,
    ) {
        let Some(first) = its.first() else { return };
        let why = plain(&first.why);
        let same = its.iter().all(|s| plain(&s.why) == why);
        // What is said of each stands behind its name.
        let each = says.is_some() || !same;
        let says = says.map(str::to_owned).or(same.then_some(why));
        let name = |s: &&Seen| {
            let name = self.read.short(&s.name);
            match plain(&s.why) {
                why if each && !why.is_empty() => format!("{name} ({why})"),
                _ => name,
            }
        };
        let names: Vec<_> = its.iter().map(name).collect();
        let (names, says) = (names.join(", "), says.unwrap_or_default());
        let col = indent + 14;
        let one = col + names.width() + 3 + says.width() <= self.width;
        let label = Span::styled(format!("{}{label}", " ".repeat(indent)), grey());
        for (i, t) in wrap(&names, self.width.saturating_sub(col))
            .into_iter()
            .enumerate()
        {
            let lead = if i == 0 {
                vec![label.clone()]
            } else {
                Vec::new()
            };
            let left = [fill(lead, col), vec![Span::raw(t)]].concat();
            let right = if one { says.clone() } else { String::new() };
            let right = vec![Span::styled(right, grey())];
            self.push(ends(left, right, self.width), spot.clone());
        }
        if !one && !says.is_empty() {
            self.text(&says, col, grey(), spot.clone());
        }
    }

    pub(in super::super) fn setup_answers(mut self) -> Vec<Row> {
        self.part = super::Part::Answers;
        let spot = Spot::Approve;
        let text = Span::styled("1. Approve and start", self.style(&spot, Style::new()));
        self.push(vec![self.lead(&spot, 0, 2), text], Some(spot));
        let spot = Spot::Wrong;
        let style = self.style(&spot, Style::new());
        let lead = vec![self.lead(&spot, 0, 2), Span::styled("2. ", style)];
        let typed = self.page.wrong();
        self.typed(
            lead,
            Some(typed),
            "Something is wrong, tell it…",
            style,
            spot,
        );
        // The page stays in view, however much they write.
        let most = (self.height / 4).max(1);
        let mut written = self.out.split_off(1);
        let at = written.iter().position(|r| r.cursor.is_some());
        written.drain(..(at.unwrap_or(0) + 1).saturating_sub(most));
        written.truncate(most);
        self.out.extend(written);
        self.out
    }

    /// The levels of an area, in a frame.
    pub(in super::super) fn setup_levels(mut self, its: &Proposed, area: Area) -> Vec<Row> {
        let Some(p) = its.levels.iter().find(|p| p.area == area) else {
            return self.out;
        };
        self.width = self.width.min(FRAME);
        let is = self.page.level_now(p).0;
        let why = match self.page.level_now(p) {
            (_, true) => format!("You changed it here, from “{}”.", p.level.name()),
            _ if p.kept => "You set it like this before.".into(),
            _ if !p.why.is_empty() => {
                format!("Set from how you worked: {}.", because(&p.why))
            }
            _ if (area, is) == (Area::Cleanup, Level::Some) => {
                "Everybody starts here: what it started, it also clears away.".into()
            }
            _ => String::new(),
        };
        let suggests = self.suggests(p);
        let can = self.page.can_pick(area);
        let head = Spot::Area(area);
        let title = vec![Span::styled(area.name(), bold())];
        let cut = self.framed(title, &head, grey(), |b| {
            b.text(&why, 0, grey(), None);
            if let Some(l) = suggests {
                let text = format!("✦ It suggests “{}”.", l.name());
                b.text(&text, 0, grey(), None);
            }
            b.out.retain(|r| r.line.width() > 0);
            b.gap();
            for (i, o) in can.iter().enumerate() {
                b.one_level(area, i + 1, o);
            }
            let note = match area {
                Area::Money => Some("To let it spend, set a limit on its page after you approve."),
                a => b.read.notes.get(&a).map(String::as_str),
            };
            if let Some(n) = note {
                b.gap();
                b.text(n, 0, grey(), None);
            }
        });
        self.page.view.cut.set(cut);
        // The frame itself is nothing to stand on.
        for r in &mut self.out {
            r.spot = r.spot.take().filter(|s| *s != head);
        }
        while self.out.last().is_some_and(|r| r.line.width() == 0) {
            self.out.pop();
        }
        self.out
    }

    /// The parts of the page that it reads for, each with what was there when it looked.
    fn looks(&mut self) {
        let count = |n: u64, one: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {one}s"),
        };
        let l = self.read.looked.as_ref();
        let github = match l {
            None => ("◦", String::new()),
            Some(l) if !l.github => ("!", "GitHub can't be read: it goes on without".into()),
            Some(l) => {
                let (issues, pulls) = (count(l.issues, "issue"), count(l.pulls, "pull request"));
                ("✓", format!("{issues} and {pulls} open"))
            }
        };
        let sessions = match l {
            None => ("◦", String::new()),
            Some(l) => ("✓", count(l.sessions, "session")),
        };
        let how = ("✻", "reading its files".to_owned());
        for (name, (sign, says)) in [
            ("How work gets done here", how),
            ("Issues and pull requests", github),
            ("Your sessions here", sessions),
        ] {
            let style = match sign {
                "✓" => Style::new().fg(GREEN),
                "!" => Style::new().fg(AMBER),
                "◦" => grey(),
                _ => Style::new(),
            };
            let line = Line::from(vec![
                Span::styled(format!("  {sign} "), style),
                Span::styled(format!("{name:<27}"), Style::new()),
                Span::styled(news::cut(&says, self.width.saturating_sub(31)), grey()),
            ]);
            self.out.push(Row::plain(line));
        }
    }

    /// While there is no page to approve.
    pub(in super::super) fn setup_reads(mut self, how: &How) -> Vec<Row> {
        let amber = Style::new().fg(AMBER);
        let said = said_of(self.read).map(plain);
        let stays =
            "You can leave: it goes on, and its row on top of your session list says when that \
                     page is ready.";
        let since = self.read.reads_since.filter(|_| said.is_none());
        let long = since.is_some_and(|s| self.at.saturating_sub(s) > LONG);
        match how {
            How::Reading(why) => {
                let text = match said {
                    Some(_) => {
                        "It corrects the page from what you wrote. That takes a few minutes."
                    }
                    None if long => {
                        "It only reads, and takes longer than usual: at 15 minutes it ends by itself, and you can \
                         start it again."
                    }
                    None => "It only reads, for a few minutes. Then you get one page to approve.",
                };
                self.text(text, 0, Style::new(), None);
                if let Some(s) = said {
                    self.text(&format!("You wrote: “{s}”"), 0, grey(), None);
                }
                if let Some(why) = why {
                    self.text(&format!("It waits: {}.", plain(why)), 0, amber, None);
                }
                if said_of(self.read).is_none() {
                    self.gap();
                    self.looks();
                }
                self.gap();
                self.text(stays, 0, grey(), None);
            }
            How::Failed(why) => {
                self.text(
                    &format!("There is no page: {}.", plain(why)),
                    0,
                    amber,
                    None,
                );
                if let Some(s) = said {
                    self.text(&format!("You wrote: “{s}”"), 0, grey(), None);
                }
            }
            _ => {
                let text =
                    "This page was written by a newer pooltime: update this one to approve it.";
                self.text(text, 0, amber, None);
            }
        }
        self.out
    }
}
