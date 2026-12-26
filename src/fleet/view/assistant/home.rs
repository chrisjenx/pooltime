//! The Assistant's first screen: one line per project, the ones that need the owner first.
//! Nothing here is counted across profiles: each profile shown has its own groups and totals.

use std::collections::{BTreeMap, HashSet};
use std::time::Instant;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::brief::Rec;
use super::rich::CardLines;
use super::sends::Way;
use super::{
    budget_text, clock, is_draft, once, one_line, option_label, risk_tag, suggestion_text, AItem,
    App, Budget, Open, ProjectRow, Scope, Sel,
};
use crate::config::{Care, Level};
use crate::fleet::proto::FleetSession;
use crate::fleet::server::assistant::repo_project;
use crate::fleet::view::model::{age, list_order, needs_input, pad, plain, work_group, Group};
use crate::fleet::view::ui::{AMBER, GREY, LAVENDER, RED};

/// A project in a profile: never one without the other.
pub(super) type Key = (String, String);

/// From this width the screens have their columns and whole words.
pub(super) const WIDE: usize = 100;
/// The project's name column at least, and where the right-hand columns start from the edge.
const NAME_WIDTH: usize = 26;
const SESSIONS_WIDTH: usize = 18;
const LEVEL_COLUMN: usize = 11;
/// The decisions listed under the cursor on a screen with at least this many rows for the list (30
/// of the terminal's), and the width of their titles.
const TALL: usize = 24;
const PREVIEWS: usize = 3;
const PREVIEW_TITLE: usize = 28;

/// A screen as drawn: at most the lines asked for, and what each is a row of.
#[derive(Default)]
pub struct Drawn {
    pub out: CardLines,
    pub rows: Vec<Option<Sel>>,
    /// Lines of the block under the cursor that don't fit under one another.
    pub over: usize,
    /// The first of its lines that shows.
    pub at: usize,
    /// How many of its lines a page key goes on by, so none is passed unread.
    pub step: usize,
    /// What stands beside it on a wide screen, and from which column.
    pub side: Option<(u16, CardLines)>,
}

impl Drawn {
    pub(super) fn line(&mut self, line: Line<'static>, sel: Option<Sel>) {
        self.out.push(line);
        self.rows.push(sel);
    }

    /// `block` below what is there, all of it the row `sel`.
    pub(super) fn block(&mut self, block: CardLines, sel: Option<&Sel>) {
        let at = self.out.len();
        self.rows
            .extend(std::iter::repeat_n(sel.cloned(), block.len()));
        if let Some((line, col)) = block.cursor {
            self.out.cursor = Some((line + at, col));
        }
        self.out.lines.extend(block.lines);
        self.out.links.extend(block.links.into_iter().map(|mut l| {
            l.line += at;
            l
        }));
    }
}

/// What a project has, for its line.
#[derive(Default)]
pub(super) struct Has<'a> {
    pub decisions: Vec<&'a AItem>,
    /// How many of them need nothing: the assistant would leave them.
    pub leaves: usize,
    /// Those of them whose session was asked for something first and is at work on that.
    pub asked: HashSet<i64>,
    /// How many more are being asked now: held, or on their way.
    pub asking: usize,
    pub to_check: Vec<&'a AItem>,
    pub handled: Vec<&'a AItem>,
    /// The jobs they put off.
    pub jobs: Vec<&'a AItem>,
    pub sessions: Vec<&'a FleetSession>,
    /// Those of them with a flag up that the owner has not dismissed: a to-do each.
    pub todos: Vec<&'a FleetSession>,
    pub row: Option<&'a ProjectRow>,
    /// Answers that came back and wait on their decision.
    pub not_sent: usize,
    /// Those of them that may have arrived.
    pub unsure: usize,
    /// Words of the owner's that were queued and don't go, but for those of an open decision.
    pub lost: usize,
    /// The sessions the owner just answered.
    pub answered: HashSet<&'a str>,
}

/// How a project's sessions stand: each counted once, one with an open decision or a flag up as
/// waiting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Tally {
    pub total: usize,
    pub waits: usize,
    /// Answered by the owner just now, and not at work on it yet.
    pub unpicked: usize,
    pub working: usize,
    pub idle: usize,
    pub scheduled: usize,
    pub done: usize,
}

impl Has<'_> {
    /// How much needs the owner: the decisions there are to make, and words that don't go.
    pub fn needs(&self) -> usize {
        self.decides() + self.lost
    }

    /// How many decisions there are to make.
    pub fn decides(&self) -> usize {
        self.decisions.len() - self.leaves - self.asked.len()
    }

    /// How many things need the owner: [`Has::needs`] and the to-dos.
    pub fn wants(&self) -> usize {
        self.needs() + self.todos.len()
    }

    /// `2 decisions · 3 to do`, without what there is none of.
    fn wanted(&self, sep: &str) -> String {
        wanted(self.decides(), self.todos.len(), sep)
    }

    /// How many wait for their session, not for the owner.
    pub fn asks(&self) -> usize {
        self.asked.len() + self.asking
    }

    pub fn tally(&self) -> Tally {
        let mut t = Tally::default();
        for s in &self.sessions {
            t.total += 1;
            let asks = self
                .decisions
                .iter()
                .any(|i| i.session_id == s.info.session_id && !self.asked.contains(&i.id));
            let id = &s.info.session_id;
            // A flag stands whatever was answered, until it is dismissed.
            let todo = self.todos.iter().any(|t| t.info.session_id == *id);
            let picks_up = !asks && !todo && needs_input(&s.info);
            if picks_up && self.answered.contains(s.info.session_id.as_str()) {
                t.unpicked += 1;
                continue;
            }
            match work_group(&s.info) {
                _ if asks || todo => t.waits += 1,
                Group::NeedsInput => t.waits += 1,
                Group::Working => t.working += 1,
                Group::Idle => t.idle += 1,
                Group::Scheduled => t.scheduled += 1,
                _ => t.done += 1,
            }
        }
        t
    }

    /// `1 PR failing`, in red: its open pull requests with a failed check. A draft's are its
    /// session's to mend, and one that any session saw merged or closed is over.
    pub fn failing(&self) -> Option<String> {
        let over = |state: &str| {
            state.eq_ignore_ascii_case("merged") || state.eq_ignore_ascii_case("closed")
        };
        let mut done = HashSet::new();
        for s in &self.sessions {
            let listed = s.info.prs.iter().map(|p| (&p.state, &p.url));
            let badge = s.info.pr.iter().map(|b| (&b.state, &b.url));
            done.extend(
                listed
                    .chain(badge)
                    .filter(|p| over(p.0) && !p.1.is_empty())
                    .map(|p| p.1),
            );
        }
        let mut urls = HashSet::new();
        for s in &self.sessions {
            for p in Open::of(s).prs {
                if p.checks_failed > 0 && !is_draft(&p) && !done.contains(&p.url) {
                    urls.insert(p.url);
                }
            }
        }
        match urls.len() {
            0 => None,
            1 => Some("1 PR failing".into()),
            n => Some(format!("{n} PRs failing")),
        }
    }

    pub fn oldest(&self) -> Option<u64> {
        let flags = self.todos.iter().filter_map(|s| s.info.needs_you.as_ref());
        (self.decisions.iter().map(|i| i.created_at))
            .chain(flags.map(|f| f.since))
            .min()
    }
}

/// `text` in at most `max` characters, cut after a whole word.
pub(super) fn clip(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max.saturating_sub(1)).collect();
    // The cut fell inside a word: back to the space before it, when there is one worth it.
    let next_is_space = text
        .chars()
        .nth(max.saturating_sub(1))
        .is_some_and(char::is_whitespace);
    let cut = match cut.rfind(' ') {
        Some(at) if !next_is_space && at > 0 => &cut[..at],
        _ => cut.as_str(),
    };
    if max == 0 {
        return String::new();
    }
    format!("{}…", cut.trim_end_matches([' ', ',', ';', ':', '.', '…']))
}

/// The first sentence of `text`, and how many come after it.
pub(super) fn first_sentence(text: &str) -> (String, usize) {
    let words: Vec<&str> = text.split_whitespace().collect();
    let ends = |w: &str| {
        w.trim_end_matches(['"', '\'', ')'])
            .ends_with(['.', '!', '?'])
    };
    let Some(first) = words.iter().position(|w| ends(w)) else {
        return (words.join(" "), 0);
    };
    let rest = &words[first + 1..];
    let mut more = rest.iter().filter(|w| ends(w)).count();
    if rest.last().is_some_and(|w| !ends(w)) {
        more += 1;
    }
    (words[..=first].join(" "), more)
}

/// `1 decision`, `4 decisions`.
pub(super) fn decisions(n: usize) -> String {
    if n == 1 {
        "1 decision".into()
    } else {
        format!("{n} decisions")
    }
}

/// `n` decisions and `todos` to do, `sep` between them; nothing of what there is none of.
pub(super) fn wanted(n: usize, todos: usize, sep: &str) -> String {
    let n = (n > 0).then(|| decisions(n));
    let todos = (todos > 0).then(|| format!("{todos} to do"));
    let both: Vec<String> = n.into_iter().chain(todos).collect();
    both.join(sep)
}

/// What the flag `s` has up asks for.
pub(super) fn todo_what(s: &FleetSession) -> String {
    let f = s.info.needs_you.as_ref();
    f.map(|f| plain(&f.what)).unwrap_or_default()
}

/// To-dos in the order the session list has their sessions in.
pub(super) fn todo_order(a: &FleetSession, b: &FleetSession) -> std::cmp::Ordering {
    let pinned = b.info.pinned.cmp(&a.info.pinned);
    pinned.then_with(|| list_order(&a.info, &b.info))
}

/// Whether the Assistant lists `s` with its project: not one of an offline machine, an automated
/// one or, with nothing up, one of no project.
pub(super) fn listed_here(s: &FleetSession) -> bool {
    let i = &s.info;
    let of_project = !i.project.is_empty() || i.needs_you.is_some();
    s.offline_since.is_none() && i.automated.is_none() && of_project
}

/// `left` and `right` on a line `width` wide (at least two spaces between them).
pub(super) fn ends(
    mut left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let w = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
    let gap = width.saturating_sub(w(&left) + w(&right)).max(2);
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(right);
    Line::from(left)
}

/// The profile a session belongs to, as the server files it.
fn profile_of<'a>(app: &'a App, s: &'a FleetSession) -> &'a str {
    if let Some(p) = s.info.profile.as_deref() {
        return p;
    }
    app.snap
        .machines
        .iter()
        .find(|m| m.name == s.machine)
        .and_then(|m| m.profiles.iter().find(|p| p.default))
        .map_or("default", |p| p.id.as_str())
}

impl App {
    /// The open decisions the owner has not answered here: what every count is of.
    fn assistant_open_decisions(&self) -> impl Iterator<Item = &AItem> {
        self.assistant
            .overview
            .iter()
            .flat_map(|ov| self.assistant_items(&ov.needs_you))
            .filter(|i| !self.assistant.taken(i.id) && !self.assistant.is_off(i.id))
    }

    /// Whether nothing is needed for item `i`: the assistant would leave it. Not one with an
    /// answer of the owner's that did not go.
    pub(super) fn assistant_leaves(&self, i: &AItem) -> bool {
        let leaves = || {
            once::of_item("rec", i, 0, || {
                self.assistant_brief_of(i, None, self.wall_ms()).rec
            })
        };
        let back = self.assistant.returned.contains_key(&i.id) || self.assistant.note_lost(i.id);
        !back && matches!(leaves(), Rec::Leave(_))
    }

    /// Everything the home screen has a line for, by profile and project.
    pub(super) fn assistant_has(&self) -> BTreeMap<Key, Has<'_>> {
        let mut out: BTreeMap<Key, Has<'_>> = BTreeMap::new();
        let key = |i: &AItem| (i.profile.clone(), i.project.clone());
        for p in self.assistant_projects() {
            out.entry((p.profile.clone(), p.project.clone()))
                .or_default()
                .row = Some(p);
        }
        for i in self.assistant_open_decisions() {
            let h = out.entry(key(i)).or_default();
            h.decisions.push(i);
            h.leaves += usize::from(self.assistant_leaves(i));
            if self.ask_waits(i) {
                h.asked.insert(i.id);
                h.answered.insert(i.session_id.as_str());
            }
        }
        if let Some(ov) = &self.assistant.overview {
            for i in self.assistant_items(&ov.to_check) {
                if !self.assistant.taken(i.id) && !self.assistant.is_off(i.id) {
                    out.entry(key(i)).or_default().to_check.push(i);
                }
            }
            for i in self.assistant_items(&ov.jobs) {
                if !self.assistant.is_off(i.id) {
                    out.entry(key(i)).or_default().jobs.push(i);
                }
            }
        }
        for i in self.assistant_handled() {
            out.entry(key(i)).or_default().handled.push(i);
        }
        let sessions = self.snap.sessions.iter();
        for s in sessions.filter(|s| listed_here(s) && self.profile.matches(&s.info)) {
            let k = (
                profile_of(self, s).to_owned(),
                super::listed_as(repo_project(&s.info.project)),
            );
            let h = out.entry(k).or_default();
            h.sessions.push(s);
            if s.info.needs_you.is_some() && self.dismissed(s).is_none() {
                h.todos.push(s);
            }
        }
        for h in out.values_mut() {
            h.todos.sort_by(|a, b| todo_order(a, b));
        }
        for a in &self.assistant.answered {
            if let Some(h) = out.get_mut(&key(&a.item)) {
                h.answered.insert(a.item.session_id.as_str());
                h.asking += usize::from(a.words.reply.asking().is_some());
            }
        }
        for n in self.assistant.notes.iter().filter(|n| n.lost) {
            let i = &n.item;
            if self.assistant_visible(&i.session_id, &i.profile) {
                let h = out.entry(key(i)).or_default();
                h.not_sent += 1;
                h.lost += usize::from(!h.decisions.iter().any(|d| d.id == i.id));
            }
        }
        for n in self.assistant.notes.iter().filter(|n| !n.lost) {
            if let Some(h) = out.get_mut(&key(&n.item)) {
                h.answered.insert(n.item.session_id.as_str());
            }
        }
        for r in self.assistant.returned.values() {
            let i = &r.item;
            if self.assistant_visible(&i.session_id, &i.profile) {
                let h = out.entry(key(i)).or_default();
                h.not_sent += 1;
                h.unsure += usize::from(r.unconfirmed);
            }
        }
        out
    }

    /// The order the projects are in: those that need the owner by how much they need, then
    /// the rest by name.
    fn home_sorted(has: &BTreeMap<Key, Has>) -> Vec<Key> {
        let mut keys: Vec<&Key> = has.keys().collect();
        keys.sort_by(|a, b| {
            let (x, y) = (&has[*a], &has[*b]);
            (y.wants().cmp(&x.wants()))
                .then_with(|| {
                    x.oldest()
                        .unwrap_or(u64::MAX)
                        .cmp(&y.oldest().unwrap_or(u64::MAX))
                })
                // What has no project goes after what has one.
                .then_with(|| (a.1.is_empty(), &a.1, &a.0).cmp(&(b.1.is_empty(), &b.1, &b.0)))
        });
        keys.into_iter().cloned().collect()
    }

    /// Work the order out again: on entering the screen, never while it is shown.
    pub(super) fn home_reorder(&mut self) {
        let order = Self::home_sorted(&self.assistant_has());
        self.assistant.home_order = order;
    }

    /// The projects as listed: by profile, in each those that need the owner and then the rest,
    /// both in the order worked out on entering (a project that came since is last).
    pub(super) fn home_keys(&self, has: &BTreeMap<Key, Has>) -> Vec<Key> {
        let mut all = self.assistant.home_order.clone();
        for k in Self::home_sorted(has) {
            if !all.contains(&k) {
                all.push(k);
            }
        }
        all.retain(|k| has.contains_key(k));
        // Each profile's together, needs-you first; a stable sort keeps the order within.
        all.sort_by_key(|k| (k.0.clone(), has[k].wants() == 0));
        all
    }

    /// The rows the cursor visits.
    pub(super) fn home_rows(&self) -> Vec<Sel> {
        self.home_keys(&self.assistant_has())
            .into_iter()
            .map(|(p, n)| Sel::Project(p, n))
            .collect()
    }

    /// The project after `key` in its own profile that needs the owner.
    pub(super) fn home_next(&self, key: &Key) -> Option<Key> {
        let has = self.assistant_has();
        let keys: Vec<Key> = self
            .home_keys(&has)
            .into_iter()
            .filter(|k| k.0 == key.0 && (k == key || has[k].wants() > 0))
            .collect();
        let at = keys.iter().position(|k| k == key);
        let (before, after) = match at {
            Some(at) => (&keys[..at], &keys[at + 1..]),
            None => (&keys[..], &[][..]),
        };
        after.iter().chain(before).next().cloned()
    }

    /// How many of `items` have an answer ready on the owner's own ground, and how many have a
    /// guess: never counted as one.
    pub(super) fn assistant_answers<'a>(
        &self,
        items: impl Iterator<Item = &'a AItem>,
        now_ms: u64,
    ) -> (usize, usize) {
        items.fold((0, 0), |(ready, guesses), i| {
            let b = self.assistant_brief_of(i, None, now_ms);
            (
                ready + usize::from(b.ready()),
                guesses + usize::from(b.guesses()),
            )
        })
    }

    /// The level as a project's line shows it: under the pause, and from what it was while a
    /// change is on its way.
    pub(super) fn assistant_level_word(&self, p: &ProjectRow) -> String {
        let word = if self.assistant_paused() && p.level > Level::Shadow {
            "shadow (paused)".to_owned()
        } else {
            p.level.as_str().to_owned()
        };
        let scope = Scope::Project {
            profile: p.profile.clone(),
            project: p.project.clone(),
        };
        let out = self
            .assistant
            .sent
            .iter()
            .any(|s| s.scope == scope && s.level.is_some() && s.shown_from.is_none());
        let was = self
            .assistant
            .fetched_projects
            .iter()
            .find(|f| f.profile == p.profile && f.project == p.project)
            .map(|f| f.level)
            .filter(|w| out && *w != p.level);
        let mut word = match was {
            Some(w) => format!("{} → {word}…", w.as_str()),
            None => word,
        };
        if p.care != Care::Normal {
            word.push_str(&format!(" · {}", p.care.as_str()));
        }
        word
    }

    /// What needs the owner in a project, after its name: the count in amber, then what is
    /// ready to agree with, or why the only one is always the owner's.
    /// In at most `room` columns where it can: what is to check goes first, then the answers.
    fn home_counts(&self, h: &Has, wide: bool, room: usize, now_ms: u64) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let used = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
        let failing = h.failing();
        let failing = failing.map(|t| Span::styled(t, Style::new().fg(RED)));
        let mut out = vec![Span::styled(h.wanted(" · "), amber)];
        let (ready, guesses) = self.assistant_answers(h.decisions.iter().copied(), now_ms);
        let tag = match h.decisions.as_slice() {
            [one] => real_risk(one),
            _ => None,
        };
        let risk = tag.is_some();
        if let Some(t) = tag {
            out.push(Span::styled(" · ", grey));
            out.push(Span::styled(t, Style::new().fg(RED)));
        } else {
            // Of one decision that is ready, all of it.
            let whole = h
                .decisions
                .iter()
                .all(|i| self.assistant_brief_of(i, None, now_ms).all_ready());
            let one = if whole { h.decisions.len() } else { 2 };
            let said = match (ready, one, wide) {
                (0, _, _) => None,
                (_, 1, true) => Some("answer ready".to_owned()),
                (_, 1, false) => {
                    let long = " · answer ready";
                    let fits = used(&out) + long.chars().count() <= room;
                    Some(if fits { "answer ready" } else { "ready" }.to_owned())
                }
                (1, _, true) => Some("1 answer ready".to_owned()),
                (n, _, true) => Some(format!("{n} answers ready")),
                (n, _, false) => Some(format!("{n} ready")),
            };
            if let Some(s) = said {
                out.push(Span::styled(format!(" · {s}"), grey));
            }
            if guesses > 0 {
                let s = if guesses == 1 { "guess" } else { "guesses" };
                out.push(Span::styled(format!(" · {guesses} {s}"), grey));
            }
        }
        if let Some(f) = failing {
            if used(&out) + 3 + f.width() > room && !risk {
                out.truncate(1);
            }
            out.push(Span::styled(" · ", grey));
            out.push(f);
        }
        if h.leaves > 0 {
            let t = format!(" · {} to leave", h.leaves);
            if used(&out) + t.chars().count() <= room {
                out.push(Span::styled(t, grey));
            }
        }
        if h.asks() > 0 {
            let t = format!(" · {} asked", h.asks());
            if used(&out) + t.chars().count() <= room {
                out.push(Span::styled(t, grey));
            }
        }
        if !h.to_check.is_empty() {
            let t = format!(" · {} to check", h.to_check.len());
            if h.failing().is_none() || used(&out) + t.chars().count() <= room {
                out.push(Span::styled(t, grey));
            }
        }
        out
    }

    /// What a project that needs nothing says instead.
    fn home_quiet(&self, key: &Key, h: &Has) -> String {
        let listed = [(h.leaves, "leave"), (h.to_check.len(), "check")];
        let listed = listed.iter().filter(|(n, _)| *n > 0);
        let asked = (h.asks() > 0).then(|| format!("{} asked", h.asks()));
        let listed: Vec<String> = (asked.into_iter())
            .chain(listed.map(|(n, to)| format!("{n} to {to}")))
            .collect();
        if !listed.is_empty() {
            return listed.join(" · ");
        }
        if !h.handled.is_empty() {
            return format!(
                "I answered {} since {}",
                h.handled.len(),
                clock(self.assistant.since)
            );
        }
        if let Some((n, at)) = self.assistant.tally.get(key) {
            return format!("{n} answered since {}", clock(*at));
        }
        let t = h.tally();
        if t.working > 0 {
            return format!("{} working", t.working);
        }
        if t.total == 0 {
            "no sessions".into()
        } else {
            "nothing open".into()
        }
    }

    /// Under the cursor: what the project's page opens on, a decision to a line where the screen
    /// has the height for it.
    fn home_previews(
        &self,
        h: &Has,
        width: usize,
        height: usize,
        now_ms: u64,
    ) -> Vec<Line<'static>> {
        if height < TALL {
            return self.home_preview(h, width, now_ms).into_iter().collect();
        }
        let grey = Style::new().fg(GREY);
        let order = self.assistant_page_order(h, now_ms);
        let mut lines: Vec<Line<'static>> = Vec::new();
        // The to-dos first, as on the page.
        let todos = || h.todos.iter().take(PREVIEWS);
        let left = PREVIEWS - todos().count();
        let shown = || order.iter().take(left);
        // What is said to each has a column; the titles have the room left of it.
        let room = width.saturating_sub(4 + PREVIEW_TITLE + 2);
        let hints: Vec<_> = todos()
            .map(|_| vec![Span::styled("to do", grey)])
            .chain(shown().map(|i| self.page_hint(i, room, now_ms)))
            .collect();
        let w = |s: &Vec<Span>| s.iter().map(Span::width).sum::<usize>();
        let hint_w = hints.iter().map(w).max().unwrap_or(0);
        let most = width.saturating_sub(4 + 2 + hint_w).max(PREVIEW_TITLE);
        let titles = shown().map(|i| self.assistant_whole_title(i, now_ms));
        let titles = todos().map(|s| todo_what(s)).chain(titles);
        let titles: Vec<String> = titles.map(|t| clip(&t, most)).collect();
        let longest = titles.iter().map(|t| t.chars().count()).max();
        let title_w = longest.unwrap_or(0).max(PREVIEW_TITLE);
        for (hint, title) in hints.into_iter().zip(titles) {
            let title = pad(&title, title_w + 2);
            let mut spans = vec![Span::styled(format!("    {title}"), grey)];
            spans.extend(hint);
            lines.push(Line::from(spans));
        }
        let all = h.todos.len() + order.len();
        if all > PREVIEWS {
            let more = format!("    {} more", all - PREVIEWS);
            lines.push(Line::styled(more, grey));
        }
        lines
    }

    /// The same on one line: the project's first decision, with what the assistant would say or its
    /// guess, then the topics of the next ones while they fit.
    fn home_preview(&self, h: &Has, width: usize, now_ms: u64) -> Option<Line<'static>> {
        let grey = Style::new().fg(GREY);
        // As the page has them.
        let order = self.assistant_page_order(h, now_ms);
        let w = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
        let more = |left: usize| match left {
            0 => String::new(),
            n => format!(" · {n} more"),
        };
        let room = width.saturating_sub(4);
        if let Some(s) = h.todos.first() {
            let end = more(h.todos.len() + order.len() - 1);
            let after = " · to do".chars().count() + end.chars().count();
            let what = clip(&todo_what(s), room.saturating_sub(after));
            return Some(Line::styled(format!("    {what} · to do{end}"), grey));
        }
        let first = room.saturating_sub(more(order.len().saturating_sub(1)).chars().count());
        let mut spans = self.home_said(order.first()?, first, now_ms);
        // With no reply ready, what the first one is about to say.
        if spans.len() == 1 {
            let i = order.first()?;
            let left = first.saturating_sub(w(&spans) + 2);
            let hint = self.page_hint(i, 40, now_ms);
            if w(&hint) <= left {
                spans.push(Span::styled(": ", grey));
                spans.extend(hint);
            }
        }
        let mut shown = 1;
        for i in &order[1..] {
            let b = self.assistant_brief_of(i, None, now_ms);
            if b.topic.is_none() {
                break;
            }
            let next = self.home_said(i, 72, now_ms);
            let tail = more(order.len() - shown - 1).chars().count();
            if w(&spans) + 3 + w(&next) + tail > room {
                break;
            }
            spans.push(Span::styled(" · ", grey));
            spans.extend(next);
            shown += 1;
        }
        spans.push(Span::styled(more(order.len() - shown), grey));
        spans.insert(0, Span::raw("    "));
        Some(Line::from(spans))
    }

    /// A decision in at most `room` characters: what it is about, and `I'd say "…"` or
    /// `guess "…"`.
    fn home_said(&self, i: &AItem, room: usize, now_ms: u64) -> Vec<Span<'static>> {
        let grey = Style::new().fg(GREY);
        let title = self.assistant_title(i, now_ms);
        let b = self.assistant_brief_of(i, None, now_ms);
        let unsent = self.assistant.unsent(i.id, room);
        let (Rec::Say(say), None) = (&b.rec, &unsent) else {
            return vec![Span::styled(clip(&title, room), grey)];
        };
        let (says, words_style) = if b.guess {
            ("guess", grey)
        } else {
            ("I'd say", Style::new())
        };
        let mut lead = format!(": {says} \"");
        let title = title.trim_end_matches(['.', '?', '!']);
        let words = clip(&first_sentence(&option_label(say)).0, 44.min(room / 2));
        let used = |lead: &str| lead.chars().count() + words.chars().count() + 1;
        let mut title = clip(title, room.saturating_sub(used(&lead)));
        // Cut short, a colon would hang on half a sentence.
        if title.ends_with('…') {
            lead = format!(" · {says} \"");
            title = clip(&title, room.saturating_sub(used(&lead)));
        }
        vec![
            Span::styled(format!("{title}{lead}"), grey),
            Span::styled(words, words_style),
            Span::styled("\"", grey),
        ]
    }

    /// The home screen in `height` lines; `side`: beside the pane that lists the decisions of the
    /// project under the cursor, so its row does not.
    pub(super) fn assistant_home(
        &self,
        width: usize,
        height: usize,
        side: bool,
        now_ms: u64,
    ) -> Drawn {
        let width = width.min(super::CARD_WIDTH);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let lavender = Style::new().fg(LAVENDER);
        let wide = width >= WIDE;
        let edge = width.saturating_sub(1);
        let mut d = Drawn::default();
        let has = self.assistant_has();
        let keys = self.home_keys(&has);
        let profiles: Vec<&String> = {
            let mut seen = HashSet::new();
            keys.iter()
                .map(|k| &k.0)
                .filter(|p| seen.insert(*p))
                .collect()
        };
        let several = profiles.len() > 1;

        // `Assistant · 15 decisions in 8 projects`, or a line for each profile when several
        // show: nothing is counted over two.
        let head = |name: String, profile: Option<&String>| {
            let mine = || {
                keys.iter()
                    .filter(|k| profile.is_none_or(|p| k.0 == **p))
                    .map(|k| &has[k])
            };
            let n: usize = mine().map(Has::decides).sum();
            let todos: usize = mine().map(|h| h.todos.len()).sum();
            let lost: usize = mine().map(|h| h.lost).sum();
            let gives = |k: &Key| has[k].decides() + has[k].todos.len();
            let own = |k: &&Key| profile.is_none_or(|p| k.0 == *p) && gives(k) > 0;
            let projects = keys.iter().filter(own).filter(|k| !k.1.is_empty()).count();
            let none: usize = (keys.iter().filter(own).filter(|k| k.1.is_empty()))
                .map(gives)
                .sum();
            let mut left = vec![Span::styled(format!(" {name}"), bold)];
            if self.assistant.overview.is_some() {
                left.push(Span::styled(" · ", grey));
                if n + todos > 0 {
                    let s = if projects == 1 { "" } else { "s" };
                    let all = wanted(n, todos, " and ");
                    let text = match (projects, none) {
                        (0, _) => all,
                        (_, 0) => format!("{all} in {projects} project{s}"),
                        _ => format!(
                            "{all}: {} in {projects} project{s}, {none} with no project",
                            n + todos - none
                        ),
                    };
                    left.push(Span::styled(text, amber));
                } else if lost > 0 {
                    left.push(Span::styled(format!("{lost} not sent"), amber));
                } else {
                    left.push(Span::styled("nothing needs you", grey));
                }
            }
            left
        };
        let budget = |profile: Option<&String>| -> Vec<Span<'static>> {
            let mine: Vec<&Budget> = self
                .assistant
                .overview
                .iter()
                .flat_map(|ov| &ov.budgets)
                .filter(|b| self.profile.id().is_none_or(|id| id == b.profile))
                .filter(|b| profile.is_none_or(|p| b.profile == *p))
                .collect();
            match mine.as_slice() {
                [one] => {
                    let t = budget_text(one);
                    let t = if wide {
                        t
                    } else {
                        t.trim_end_matches(" this week").to_owned()
                    };
                    vec![Span::styled(t, grey)]
                }
                _ => Vec::new(),
            }
        };
        if several {
            d.line(Line::styled(" Assistant", bold), None);
        } else {
            d.line(
                ends(head("Assistant".into(), None), budget(None), edge),
                None,
            );
        }
        if self.assistant_paused() {
            d.line(
                Line::styled(
                    " Paused: nothing is sent, everything runs at shadow · P to resume",
                    amber,
                ),
                None,
            );
        }
        d.line(Line::raw(""), None);
        if self.assistant.overview.is_none() {
            d.line(Line::styled(" loading…", grey), None);
            return d;
        }

        // The columns: one width for the whole screen.
        let name_w = keys
            .iter()
            .map(|k| project_name(&k.1).chars().count() + 2)
            .max()
            .unwrap_or(0)
            .clamp(NAME_WIDTH, (width / 3).max(NAME_WIDTH));
        // Each session of no project has a level of its own.
        let level_of = |k: &Key, h: &Has| match h.row {
            Some(p) => Some(self.assistant_level_word(p)),
            None => k.1.is_empty().then(|| "per session".to_owned()),
        };
        let suggest = |h: &Has| h.row.and_then(suggestion_text);
        let level_w = has
            .iter()
            .map(|(k, h)| {
                level_of(k, h).map_or(0, |l| l.chars().count())
                    + suggest(h).map_or(0, |s| s.chars().count() + 3)
                    + 2
            })
            .max()
            .unwrap_or(0)
            .clamp(LEVEL_COLUMN, 40);
        // The wait takes the last five columns.
        let level_at = edge.saturating_sub(level_w + 4);
        let sessions_at = level_at.saturating_sub(SESSIONS_WIDTH);
        let columns = |mut left: Vec<Span<'static>>,
                       sessions: String,
                       level: Vec<Span<'static>>,
                       wait: String| {
            if wide {
                let to = |left: &mut Vec<Span<'static>>, col: usize| {
                    let used: usize = left.iter().map(Span::width).sum();
                    left.push(Span::raw(" ".repeat(col.saturating_sub(used).max(1))));
                };
                to(&mut left, sessions_at);
                left.push(Span::styled(sessions, grey));
                to(&mut left, level_at);
                left.extend(level);
            }
            ends(left, vec![Span::styled(wait, grey)], edge)
        };

        // One unit per line or project: the screen scrolls by whole ones.
        struct Unit {
            sel: Option<Sel>,
            needs: bool,
            /// A blank line that goes first when the rows are short.
            blank: bool,
            lines: Vec<Line<'static>>,
            /// Under its first line, only where nothing scrolls off for it.
            if_room: Option<Line<'static>>,
        }
        let plain = |line: Line<'static>| Unit {
            sel: None,
            needs: false,
            blank: false,
            lines: vec![line],
            if_room: None,
        };
        let mut units: Vec<Unit> = Vec::new();
        for profile in &profiles {
            let mine: Vec<&Key> = keys.iter().filter(|k| k.0 == **profile).collect();
            if several {
                if !units.is_empty() {
                    units.push(plain(Line::raw("")));
                }
                let name = self.profile_label(profile);
                units.push(plain(ends(
                    head(name, Some(profile)),
                    budget(Some(profile)),
                    edge,
                )));
                units.push(plain(Line::raw("")));
            }
            let (need, quiet): (Vec<&Key>, Vec<&Key>) =
                mine.iter().partition(|k| has[**k].wants() > 0);
            if wide && !need.is_empty() {
                units.push(plain(columns(
                    vec![Span::styled(" Needs you", bold)],
                    "sessions".into(),
                    vec![Span::styled("level", grey)],
                    "wait".into(),
                )));
            }
            for (n, k) in need.iter().chain(&quiet).enumerate() {
                let h = &has[*k];
                let needs = h.wants() > 0;
                if n == need.len() && (wide || !need.is_empty()) {
                    if !need.is_empty() {
                        units.push(Unit {
                            blank: true,
                            ..plain(Line::raw(""))
                        });
                    }
                    if wide {
                        let first = need.is_empty();
                        let head = vec![Span::styled(" Nothing needs you", bold)];
                        units.push(plain(if first {
                            columns(
                                head,
                                "sessions".into(),
                                vec![Span::styled("level", grey)],
                                String::new(),
                            )
                        } else {
                            Line::from(head)
                        }));
                    }
                } else if n > 0 && needs && wide {
                    units.push(Unit {
                        blank: true,
                        ..plain(Line::raw(""))
                    });
                }
                let sel = Sel::Project(k.0.clone(), k.1.clone());
                let selected = self.assistant.sel.as_ref() == Some(&sel);
                let mut name_style = if needs { bold } else { Style::new() };
                if selected {
                    name_style = name_style.fg(LAVENDER);
                }
                let mut left = vec![
                    Span::styled(if selected { "❯ " } else { "  " }, lavender),
                    Span::styled(
                        pad(&clip(&project_name(&k.1), name_w - 2), name_w),
                        name_style,
                    ),
                ];
                let not_sent =
                    (h.not_sent > 0).then(|| super::sends::did_not_go(h.not_sent, h.unsure));
                let wait = age(now_ms, h.oldest());
                let end = if wide {
                    sessions_at
                } else {
                    edge.saturating_sub(wait.chars().count())
                };
                let after = 1 + not_sent.as_ref().map_or(0, |t| t.len() + 3);
                let room = end.saturating_sub(name_w + 2 + after);
                let counts = h.decides() + h.todos.len() > 0;
                if counts {
                    left.extend(self.home_counts(h, wide, room, now_ms));
                } else if !needs {
                    let quiet = self.home_quiet(k, h);
                    let failing = h.failing();
                    let alone = failing
                        .as_ref()
                        .is_some_and(|f| f.chars().count() + 3 + quiet.chars().count() > room);
                    if let Some(f) = failing {
                        left.push(Span::styled(f, Style::new().fg(RED)));
                    }
                    if !alone {
                        let sep = if h.failing().is_some() { " · " } else { "" };
                        left.push(Span::styled(format!("{sep}{quiet}"), grey));
                    }
                }
                if let Some(t) = not_sent {
                    if counts || !needs {
                        left.push(Span::styled(" · ", grey));
                    }
                    left.push(Span::styled(t, amber));
                }
                let t = h.tally();
                let sessions = match (t.total, t.working) {
                    (0, _) => "0".to_owned(),
                    (n, 0) => format!("{n}, none working"),
                    (n, w) => format!("{n}, {w} working"),
                };
                let mut level: Vec<Span<'static>> = level_of(k, h)
                    .map(|l| Span::styled(l, grey))
                    .into_iter()
                    .collect();
                if let Some(s) = suggest(h) {
                    level.push(Span::styled(" · ", grey));
                    level.push(Span::raw(s));
                }
                let mut lines = vec![columns(left, sessions, level, wait)];
                let preview = if selected && !side {
                    self.home_previews(h, edge, height, now_ms)
                } else {
                    Vec::new()
                };
                // One that needs nothing keeps to its line, unless the cursor is on it. Under the
                // cursor an old sentence gives way to the topics, which are current.
                let standing = if needs || selected {
                    self.standing_of(k, h, now_ms)
                        .filter(|s| s.dated.is_none() || preview.is_empty())
                } else {
                    None
                };
                let mut if_room = None;
                match standing {
                    Some(s) if wide => lines.push(s.home_line(edge)),
                    Some(s) if selected && s.dated.is_none() => {
                        if_room = Some(s.short_line(edge));
                    }
                    _ => {}
                }
                lines.extend(preview);
                units.push(Unit {
                    sel: Some(sel),
                    needs,
                    blank: false,
                    lines,
                    if_room,
                });
            }
            let handled: usize = mine.iter().map(|k| has[*k].handled.len()).sum();
            if handled > 0 {
                units.push(plain(Line::raw("")));
                units.push(plain(Line::styled(
                    format!(
                        " Since {} I answered {handled} for you",
                        clock(self.assistant.since)
                    ),
                    grey,
                )));
            }
        }
        if keys.is_empty() {
            units.push(plain(Line::styled("  No projects yet.", grey)));
        }

        let room = height.saturating_sub(d.out.len());
        let tall = |u: &[Unit]| u.iter().map(|u| u.lines.len()).sum::<usize>();
        if tall(&units) > room {
            units.retain(|u| !u.blank);
        }
        if tall(&units) < room {
            if let Some((u, l)) = units
                .iter_mut()
                .find_map(|u| u.if_room.take().map(|l| (u, l)))
            {
                u.lines.insert(1, l);
            }
        }
        let (mut from, mut to) = (0, units.len());
        if tall(&units) > room {
            let at = units
                .iter()
                .position(|u| u.sel.is_some() && u.sel == self.assistant.sel)
                .unwrap_or(0);
            // A row says how much is below, and one how much is above when there is any.
            let below = room.saturating_sub(1).max(1);
            let room = if tall(&units[..=at]) <= below {
                below
            } else {
                below.saturating_sub(1).max(1)
            };
            while from < at && tall(&units[from..=at]) > room {
                from += 1;
            }
            to = at + 1;
            while to < units.len() && tall(&units[from..=to]) <= room {
                to += 1;
            }
        }
        let count = |u: &[Unit]| u.iter().filter(|u| u.sel.is_some()).count();
        let mark = |text: String| ends(Vec::new(), vec![Span::styled(text, grey)], edge);
        let above = count(&units[..from]);
        if above > 0 {
            d.line(mark(format!("↑ {above} above")), None);
        }
        let below = &units[to..];
        let more = match below.iter().filter(|u| u.needs).count() {
            0 if count(below) > 0 => Some(format!("↓ {} below", count(below))),
            0 => None,
            1 => Some("↓ 1 more needs you".to_owned()),
            n => Some(format!("↓ {n} more need you")),
        };
        for u in units.drain(from..to) {
            for l in u.lines {
                d.line(l, u.sel.clone());
            }
        }
        if let Some(m) = more {
            d.line(mark(m), None);
        }
        d
    }

    /// Beside the projects on a wide screen: the decisions of the one under the cursor, as its
    /// page has them, with what the assistant would say to each.
    pub(super) fn home_side(&self, width: usize, height: usize, now_ms: u64) -> Option<CardLines> {
        let Some(Sel::Project(p, n)) = &self.assistant.sel else {
            return None;
        };
        let all = self.assistant_has();
        let h = all.get(&(p.clone(), n.clone()))?;
        if h.decisions.is_empty() && h.todos.is_empty() {
            return None;
        }
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let room = width.saturating_sub(2);
        let mut out = CardLines::default();
        out.push(Line::styled(
            format!(" {}", clip(&project_name(n), room)),
            bold,
        ));
        // A title, and what is said to it: the to-dos first, as on the page.
        let todos = h.todos.iter().map(|s| {
            let said = vec![Span::raw(" "), Span::styled("to do", grey)];
            let since = s.info.needs_you.as_ref().map(|f| f.since);
            (todo_what(s), said, age(now_ms, since))
        });
        let list = self.assistant_page_order(h, now_ms).into_iter().map(|i| {
            let when = age(now_ms, Some(i.created_at));
            let hint = room.saturating_sub(when.len() + " · ".len());
            let mut said = vec![Span::raw(" ")];
            said.extend(self.page_hint(i, hint, now_ms));
            (self.assistant_title(i, now_ms), said, when)
        });
        let list: Vec<_> = todos.chain(list).collect();
        let total = list.len();
        for (at, (title, mut spans, when)) in list.into_iter().enumerate() {
            // A blank line and two of its own; the last row says how many are left.
            if out.len() + 3 + usize::from(at + 1 < total) > height {
                out.push(Line::styled(format!(" ↓ {} more", total - at), grey));
                break;
            }
            out.push(Line::raw(""));
            out.push(Line::raw(format!(" {}", clip(&title, room))));
            spans.push(Span::styled(format!(" · {when}"), grey));
            out.push(Line::from(spans));
        }
        out.lines.truncate(height);
        Some(out)
    }

    /// `enter`, `→` or a click on a project.
    pub(super) fn home_open(&mut self, now: Instant) {
        if let Some(Sel::Project(p, n)) = self.assistant.sel.clone() {
            self.open_page((p, n), now);
        }
    }

    /// Whether an answer is still held.
    pub(super) fn assistant_holding(&self) -> bool {
        self.assistant
            .answered
            .iter()
            .any(|a| matches!(a.way, Way::Held { now: false, .. }))
    }
}

/// A project's name, or what stands for none.
pub(super) fn project_name(project: &str) -> String {
    if project.is_empty() {
        super::NO_PROJECT.to_owned()
    } else {
        one_line(project)
    }
}

/// The always-ask tag of an item when it names a real risk: "your call" says nothing here,
/// every decision held for the owner is.
pub(super) fn real_risk(i: &AItem) -> Option<String> {
    risk_tag(i)
        .filter(|(t, red)| *red && t != "your call")
        .map(|(t, _)| t)
}
