//! A job for the owner, above its question. The page has its steps with what leads them in; the card
//! the passages they stand in, as written. Only the steps have a mark: what is around them is dimmed,
//! and whatever is not here is said.

use std::ops::Range;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::asks::cut_cols;
use super::super::block::Frame;
use super::super::rich::{CardLines, CardLink, Linker};
use super::super::todo::{
    as_written, besides, coded, is_step, plain, put, read, said_in, stands, undashed, Piece, Says,
    PLACES,
};
use super::super::{code_rows, message_len, one_line, table, AItem, App};
use super::{Fill, Tab};
use crate::fleet::proto::{ItemBrief, TodoLine, TodoPassage, TodoStep};
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{safe_url, AMBER, GREY};

/// What tells a step from what is around it, without colour too.
const STEP: &str = "▸ ";
/// How many rows may stand between what the job is and its first step where the card opens on the
/// first of them; else it opens on what leads the steps in.
const NEAR: usize = 6;

/// The job of `i`, where it is one.
pub(super) fn job_of(i: &AItem) -> Option<&ItemBrief> {
    i.brief.as_deref().filter(|b| b.job == Some(true))
}

/// Whether `i` is a job for the owner.
pub(in crate::fleet::view::assistant) fn is_job(i: &AItem) -> bool {
    job_of(i).is_some()
}

/// Where the step `n` of `b` stands, as [`stands`] says it.
fn place(b: &ItemBrief, n: usize) -> String {
    let is = |l: &TodoLine| l.step == Some(n as u32);
    let p = b.passages.iter().find(|p| p.lines.iter().any(is));
    let s = &b.todo[n];
    stands(&s.from, s.link.as_deref(), p.and_then(|p| p.at))
}

/// `, from #52`: where the steps of a job stand.
fn from_where(b: &ItemBrief) -> String {
    let mut from: Vec<String> = Vec::new();
    for of in (0..b.todo.len()).map(|n| place(b, n)) {
        if !from.contains(&of) {
            from.push(of);
        }
    }
    let from: Vec<&str> = from
        .iter()
        .map(|f| f.strip_prefix("issue ").unwrap_or(f))
        .collect();
    match from[..] {
        [] => String::new(),
        [one] => format!(", from {one}"),
        [one, two] => format!(", from {one} and {two}"),
        [one, ..] => format!(", from {one} and {} more", from.len() - 1),
    }
}

/// The cells of a table's row, as they are read.
fn cells(l: &TodoLine) -> Option<Vec<String>> {
    let row = table::cells(&l.text).filter(|_| !l.code)?;
    Some(row.iter().map(|c| read(l, c)).collect())
}

/// The passage of `b` that stands in the message `text` that asks, where the card has it: which it is,
/// where in the text, and all of its lines there, also those it has no room for.
pub(super) fn in_message(b: &ItemBrief, text: &str) -> Option<(usize, Range<usize>, TodoPassage)> {
    let own = |p: &TodoPassage| p.link.is_none() && p.at.is_none();
    let (k, p) = b.passages.iter().enumerate().find(|(_, p)| own(p))?;
    let first = p.lines.first().filter(|l| !l.text.is_empty())?;
    // The same words may be there more than once.
    let from = text.match_indices(first.text.as_str());
    from.map(|(at, _)| at).find_map(|from| {
        let (mut at, mut n) = (from, first.n);
        let mut lines: Vec<TodoLine> = Vec::new();
        for l in &p.lines {
            let next = at + text[at..].find(l.text.as_str())?;
            let between = text[at..next].lines().map(str::trim);
            let blank = |t: &&str| !t.is_empty() && !table::is_rule(t) && !t.starts_with("```");
            let between: Vec<&str> = between.filter(blank).collect();
            // What it says it leaves out, and nothing else.
            if !between.is_empty() && l.n <= n {
                return None;
            }
            lines.extend(between.into_iter().map(|t| TodoLine {
                text: t.to_owned(),
                ..TodoLine::default()
            }));
            lines.push(l.clone());
            (at, n) = (next + l.text.len(), l.n + 1);
        }
        for (n, l) in (1..).zip(&mut lines) {
            l.n = n;
        }
        let of = lines.len() as u32;
        let p = TodoPassage {
            of,
            rest: 0,
            lines,
            ..p.clone()
        };
        Some((k, from..at, p))
    })
}

/// What stands between two steps of a passage, and how many lines of that aren't here.
struct Between<'a> {
    lines: Vec<&'a TodoLine>,
    left: usize,
}

impl Between<'_> {
    fn len(&self) -> usize {
        self.lines.len() + self.left
    }

    /// Whether it is shown, and not only told.
    fn shows(&self) -> bool {
        self.left == 0 && self.lines.len() <= 2
    }
}

/// What the page has of the passages, but the steps: each line with the number of its step.
#[derive(Default)]
struct Around<'a> {
    /// What leads a step in, once each.
    over: Vec<(usize, &'a TodoLine)>,
    /// What stands between a step and the next: it may turn that around, too.
    between: Vec<(usize, Between<'a>)>,
    /// The line after the last step of a passage: it may turn the steps around.
    after: Vec<(usize, &'a TodoLine)>,
    /// How many lines of the passages the page has, the steps too.
    has: usize,
}

/// How many lines before what leads the first step in the page has, of the message that asks.
const LED: usize = 3;

/// Whether the steps of `i` stand in the message that asks, so that the page has it only here.
fn asks_here(i: &AItem, b: &ItemBrief) -> bool {
    let text = i.asked.as_deref().map_or("", |a| a.text.as_str());
    in_message(b, text).is_some()
}

/// `table`: with the head of a table. `led`: with what stands before the steps in the session's own
/// message.
fn around(b: &ItemBrief, table: bool, led: bool) -> Around<'_> {
    let mut out = Around::default();
    let mut has = std::collections::BTreeSet::new();
    for (n, s) in b.todo.iter().enumerate() {
        for (k, p) in b.passages.iter().enumerate() {
            let is = |l: &TodoLine| l.step == Some(n as u32);
            let Some(at) = p.lines.iter().position(is) else {
                continue;
            };
            let own = led && p.link.is_none() && p.at.is_none();
            let first = own && !p.lines[..at].iter().any(is_step);
            let mut far = p.lines[..at].iter().rev().filter(|l| !l.over);
            let far = far.nth(LED).map_or(0, |l| l.n);
            let leads = |l: &&TodoLine| l.step.is_none() && (l.over || (first && l.n > far));
            for l in p.lines[..at].iter().filter(leads) {
                if !table && cells(l).is_some() {
                    continue;
                }
                if has.insert((k, l.n)) && !said_in(l, &s.text) {
                    out.over.push((n, l));
                }
            }
            has.extend(p.lines.iter().filter(|l| is(l)).map(|l| (k, l.n)));
            let last = p.lines.iter().rposition(is_step);
            let last = last.filter(|at| is(&p.lines[*at]));
            let next = last.and_then(|at| p.lines.get(at + 1));
            if let Some(l) = next.filter(|l| l.after) {
                has.insert((k, l.n));
                out.after.push((n, l));
            }
        }
    }
    for (k, p) in b.passages.iter().enumerate() {
        let steps: Vec<usize> = (0..p.lines.len())
            .filter(|n| is_step(&p.lines[*n]))
            .collect();
        for w in steps.windows(2) {
            let (from, to) = (&p.lines[w[0]], &p.lines[w[1]]);
            let (Some(n), Some(_)) = (from.step, to.step) else {
                continue;
            };
            let all = &p.lines[w[0] + 1..w[1]];
            let gap = to.n.saturating_sub(from.n + 1) as usize;
            // What leads the next step in is told as that.
            let between = Between {
                lines: all.iter().filter(|l| !l.over).collect(),
                left: gap.saturating_sub(all.len()),
            };
            if between.len() == 0 {
                continue;
            }
            if between.shows() {
                has.extend(between.lines.iter().map(|l| (k, l.n)));
            }
            out.between.push((n as usize, between));
        }
    }
    out.has = has.len();
    out
}

/// What decides what the owner does: what it is and where, the steps, what leads them in and what
/// stands between them and right after.
pub(super) fn deciding(i: &AItem) -> Vec<String> {
    let Some(b) = job_of(i) else {
        return Vec::new();
    };
    let step = |s: &TodoStep| {
        let part = |t: &Option<String>| t.clone().unwrap_or_default();
        format!(
            "{}\n{}\n{}\n{}",
            s.text,
            part(&s.value),
            s.open,
            part(&s.note)
        )
    };
    let place = b.job_where.as_ref().map(|w| format!("{w:?}"));
    let job = b.job_what.iter().cloned().chain(place);
    // What its message has before the steps changes with that.
    let said = around(b, true, false);
    let between = (said.between.iter()).map(|(n, b)| {
        let lines: Vec<&str> = b.lines.iter().map(|l| l.text.as_str()).collect();
        format!("{n}\n{}\n{}", b.left, lines.join("\n"))
    });
    let between: Vec<String> = between.collect();
    let said = said.over.into_iter().chain(said.after);
    let said = said.map(|(n, l)| format!("{n}\n{}", l.text));
    let extra = b.passages.iter().flat_map(|p| &p.lines);
    let heading = |l: &TodoLine| !l.code && l.text.trim_start().starts_with('#');
    let extra = extra
        .filter(|l| l.extra || heading(l))
        .map(|l| l.text.clone());
    let steps = b.todo.iter().map(step);
    let all = job.chain(steps).chain(said).chain(between);
    all.chain(extra).collect()
}

impl App {
    /// What there is to do for the owner: what, where, and the steps.
    pub(super) fn dialog_job(
        &self,
        out: &mut CardLines,
        i: &AItem,
        title: &str,
        linker: Linker,
        fr: &Frame,
    ) {
        let Some(b) = job_of(i) else {
            return;
        };
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let text_w = fr.edge.saturating_sub(fr.text).max(8);
        let label = |l: &str, style: Style| {
            let l = pad(l, fr.text - fr.indent);
            Span::styled(format!("{}{l}", " ".repeat(fr.indent)), style)
        };
        let blank = || vec![Span::raw(" ".repeat(fr.text))];
        let from = out.len();
        let what = b.job_what.as_deref().unwrap_or(title);
        let mut what = one_line(what).trim_end_matches('.').to_owned();
        // The card has the message above, with the steps that stand in it.
        let above = self.steps_above(i).filter(|_| fr.full);
        let is_above = |n: usize| {
            above
                .as_ref()
                .is_some_and(|p| p.lines.iter().any(|l| l.step == Some(n as u32)))
        };
        what.push_str(
            &match !b.todo.is_empty() && (0..b.todo.len()).all(is_above) {
                true => ", as marked above".to_owned(),
                false => from_where(b),
            },
        );
        let urls = self.look_urls(i);
        let looked = self.assistant.looked.get(&i.id);
        let mut key = self.look_key(i, looked, &urls, text_w);
        if let Some(s) = key.last_mut().filter(|s| s.content.starts_with(" look")) {
            s.content = " open it".into();
        }
        let first = vec![label("Your job", amber)];
        let at = (text_w, fr.edge);
        out.wrapped_right(first, blank(), &what, linker, at, key, bold);
        if let Some(w) = b.job_where.as_ref().filter(|w| !w.label.trim().is_empty()) {
            let known = i.looks.iter().position(|l| l.target == w.target);
            let url = known.and_then(|n| urls.get(n).cloned().flatten());
            let web = w.target.starts_with("https://") && safe_url(&w.target);
            let url = url.or(web.then(|| w.target.clone()));
            let text = cut_cols(&one_line(&w.label), text_w);
            let mut style = Style::new();
            if let Some(url) = url {
                style = style.add_modifier(Modifier::UNDERLINED);
                out.links.push(CardLink {
                    line: out.lines.len(),
                    col: fr.text,
                    text: text.clone(),
                    url,
                    fg: None,
                    bold: false,
                });
            }
            let row = vec![label("Where", grey), Span::styled(text, style)];
            out.push(Line::from(row));
        }
        let of = (b, fr.fit.said > 0 && asks_here(i, b));
        if !fr.full || b.passages.is_empty() {
            job_steps(out, of, |_| true, linker, fr);
            return;
        }
        let mut lead = None;
        let own = |p: &&TodoPassage| above.is_some() && p.link.is_none() && p.at.is_none();
        for p in b.passages.iter().filter(|p| !own(p)) {
            // One alone is named in the row above.
            if b.passages.len() > 1 || b.todo.is_empty() {
                let mut piece = Piece::say("", grey);
                let from = stands(&p.from, p.link.as_deref(), p.at);
                piece.name = from.strip_prefix("issue ").unwrap_or(&from).to_owned();
                piece.link.clone_from(&p.link);
                put(out, vec![piece], |_| blank(), self.opens(i), fr);
            }
            let first = passage(out, p, &b.todo, linker, (fr.text, fr.edge));
            lead = lead.or(first);
        }
        // A step that stands in none of them.
        let stands = |n: usize| {
            let mut all = b.passages.iter().flat_map(|p| &p.lines);
            all.any(|l| l.step == Some(n as u32))
        };
        job_steps(out, of, |n| !stands(n), linker, fr);
        if above.is_none() {
            opens_at(out, from, lead);
        }
    }

    /// The passage of the job of `i` that the card shows in the message that asks.
    fn steps_above(&self, i: &AItem) -> Option<TodoPassage> {
        Some(in_message(job_of(i)?, &i.asked.as_deref()?.text)?.2)
    }

    /// Where a link of the job of `i` opens.
    fn opens(&self, i: &AItem) -> impl Fn(&str) -> Option<String> {
        let urls = self.look_urls(i);
        let all: Vec<(String, Option<String>)> = (i.looks.iter())
            .map(|l| l.target.clone())
            .zip(urls)
            .collect();
        move |link| match all.iter().find(|(t, _)| t == link) {
            Some((_, url)) => url.clone(),
            // One that nobody looked at.
            None => (link.starts_with("https://") && safe_url(link)).then(|| link.to_owned()),
        }
    }

    /// Under the steps: that there is more around them, and where else some may be; or that none were
    /// found.
    pub(super) fn dialog_elsewhere(&self, out: &mut CardLines, i: &AItem, f: &Fill, fr: &Frame) {
        let Some(b) = job_of(i) else {
            return;
        };
        let says = match b.todo.is_empty() {
            true => Says::NotFound,
            false => Says::Steps,
        };
        // What stands further from the steps may still be about them, so it counts.
        let all = |p: &TodoPassage| (p.of + p.rest) as usize;
        let of: usize = b.passages.iter().map(all).sum();
        let led = fr.fit.said > 0 && asks_here(i, b);
        let more = of > around(b, fr.fit.table, led).has;
        // The message that asks is on the card whole, and counted as it is above.
        let text = i.asked.as_deref().map_or("", |a| a.text.as_str());
        let own = in_message(b, text).map(|(k, ..)| k);
        let counts = b
            .passages
            .iter()
            .enumerate()
            .map(|(k, p)| match own == Some(k) {
                true => (message_len(text), message_len(text)),
                false => (p.lines.len(), all(p)),
            });
        let (has, of) = counts.fold((0, 0), |a, c| (a.0 + c.0, a.1 + c.1));
        let hidden = (!fr.full && more).then(|| {
            let lines = match of > has {
                true => format!("{has} of {of} lines"),
                false => format!("all {of} lines"),
            };
            match f.tab {
                // `→` is the question there.
                Tab::Job => format!("{lines} are on the card"),
                _ => format!("→ {lines} as written"),
            }
        });
        let lead = |_| vec![Span::raw(" ".repeat(fr.text))];
        if fr.full && b.also.len() > PLACES {
            // Every one of them once; the row that stays has the first.
            let all = besides(&Says::Steps, Some(b), None, true);
            put(out, all, lead, self.opens(i), fr);
        }
        let few = fr.full && b.also.len() <= PLACES;
        let pieces = besides(&says, Some(b), hidden, few);
        put(out, pieces, lead, self.opens(i), fr);
    }
}

/// The card opens at `from`, or on what leads the steps in where they are far below it.
pub(super) fn opens_at(out: &mut CardLines, from: usize, lead: Option<usize>) {
    out.start = match (lead, out.steps.first()) {
        (Some(lead), Some(step)) if step - from > NEAR => Some(lead),
        (_, Some(_)) => Some(from),
        _ => None,
    };
}

/// The steps of `b` that `shows`, `led` by their message ([`around`]), under what leads them in, names and values in two columns.
fn job_steps(
    out: &mut CardLines,
    (b, led): (&ItemBrief, bool),
    shows: impl Fn(usize) -> bool,
    linker: Linker,
    fr: &Frame,
) {
    let grey = Style::new().fg(GREY);
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let text_w = fr.edge.saturating_sub(fr.text + STEP.width()).max(8);
    let blank = || " ".repeat(fr.text + STEP.width());
    let said = |t: &str| one_line(&coded(t));
    // Where the names are short.
    let name = |s: &TodoStep| {
        let named = s.value.is_some() || s.open;
        named.then(|| one_line(s.what()))
    };
    let most = if text_w < 78 { 20 } else { 26 };
    let widths = b.todo.iter().filter_map(name).map(|n| n.width());
    let col = widths.filter(|w| *w <= most).max().unwrap_or(0) + 2;
    let has = around(b, fr.fit.table, led);
    for (n, s) in b.todo.iter().enumerate().filter(|(n, _)| shows(*n)) {
        let beside = |out: &mut CardLines, lines: &[(usize, &TodoLine)], bare: bool| {
            let mut lines = lines.iter().filter(|(k, _)| *k == n && !fr.full).peekable();
            while let Some((_, l)) = lines.next() {
                let mut at = l.n;
                let mut text = match cells(l) {
                    Some(row) if row.len() > 1 => table::lined(&row, &vec![col - 2; row.len() - 1]),
                    Some(row) => (String::new(), row.concat()),
                    // Only a step looks like one.
                    None if bare => (String::new(), read(l, undashed(&l.text))),
                    None => (String::new(), read(l, &l.text)),
                };
                // The rest of its paragraph runs on.
                while let Some((_, more)) = lines.next_if(|(_, m)| m.joined && m.n == at + 1) {
                    text.1 = format!("{} {}", text.1, plain(&more.text));
                    at = more.n;
                }
                let first = vec![Span::raw(blank()), Span::styled(text.0.clone(), grey)];
                let next = vec![Span::raw(blank() + &" ".repeat(text.0.width()))];
                let room = text_w.saturating_sub(text.0.width()).max(8);
                out.wrapped(first, next, &text.1, linker, room, None, grey);
            }
        };
        // After its last row, whatever that is.
        let after = |out: &mut CardLines| {
            beside(out, &has.after, true);
            for (_, b) in has.between.iter().filter(|(k, _)| *k == n && !fr.full) {
                if b.shows() {
                    let lines: Vec<(usize, &TodoLine)> = b.lines.iter().map(|l| (n, *l)).collect();
                    beside(out, &lines, true);
                    continue;
                }
                let s = if b.len() == 1 { "" } else { "s" };
                let said = format!("… {} line{s}", b.len());
                out.push(Line::from(vec![
                    Span::raw(blank()),
                    Span::styled(said, grey),
                ]));
            }
        };
        beside(out, &has.over, false);
        out.steps.push(out.len());
        let short = name(s).filter(|n| n.width() + 2 <= col);
        let open = s.open.then(|| match s.note.as_deref().map(one_line) {
            Some(n) if !n.is_empty() => ("not settled", format!(" · {n}")),
            _ => ("not settled", String::new()),
        });
        let mut first = vec![
            Span::raw(" ".repeat(fr.text)),
            Span::styled(STEP.to_owned(), grey),
        ];
        let (lead, text) = match (&short, &s.value) {
            (Some(n), v) => {
                first.push(Span::raw(pad(n, col)));
                (col, v.as_deref().map(said).unwrap_or_default())
            }
            (None, _) => (0, said(if s.open { s.what() } else { &s.text })),
        };
        let next = || vec![Span::raw(blank() + &" ".repeat(lead))];
        let room = text_w.saturating_sub(lead).max(8);
        let Some((state, note)) = open else {
            out.wrapped(first, next(), &text, linker, room, None, Style::new());
            after(out);
            continue;
        };
        if !text.is_empty() {
            // Too long for the column: how it stands goes under it.
            out.wrapped(first, next(), &text, linker, room, None, Style::new());
            first = next();
        }
        first.push(Span::styled(state, bold));
        let used = state.width();
        let (row, room) = (first.clone(), room.saturating_sub(used).max(8));
        if note.is_empty() {
            out.push(Line::from(row));
        } else {
            first.push(Span::styled(" · ", grey));
            let note = note.trim_start_matches(" · ");
            let room = room.saturating_sub(3).max(8);
            // Where rows are short its card has the rest.
            let most = (!fr.full && !fr.fit.told).then_some(1);
            out.wrapped(first, next(), note, linker, room, most, Style::new());
        }
        after(out);
    }
    let extra = b.passages.iter().flat_map(|p| &p.lines);
    let extra = extra.filter(|l| l.extra).count();
    if extra > 0 && !fr.full {
        let s = if extra == 1 { "" } else { "s" };
        let said = format!("+{extra} more step{s} on the card");
        // Each of them counts where this row is cut off.
        out.steps.extend(std::iter::repeat_n(out.len(), extra));
        out.push(Line::from(vec![
            Span::raw(blank()),
            Span::styled(cut_cols(&said, text_w), grey),
        ]));
    }
}

/// The passage `p` as written, from the column `text`: its steps marked, the rest dimmed, and what is left out of it told. The
/// first line of what leads the steps in.
pub(super) fn passage(
    out: &mut CardLines,
    p: &TodoPassage,
    steps: &[TodoStep],
    linker: Linker,
    (from, edge): (usize, usize),
) -> Option<usize> {
    let open = |l: &TodoLine| {
        let step = l.step.and_then(|n| steps.get(n as usize));
        step.is_some_and(|s| s.open)
    };
    let grey = Style::new().fg(GREY);
    let text_w = edge.saturating_sub(from + STEP.width()).max(8);
    let blank = || " ".repeat(from + STEP.width());
    let plural = |n: u32| if n == 1 { "" } else { "s" };
    let left = |out: &mut CardLines, n: u32| {
        if n > 0 {
            let said = cut_cols(&format!("… {n} line{} left out here", plural(n)), text_w);
            out.push(Line::from(vec![
                Span::raw(blank()),
                Span::styled(said, grey),
            ]));
        }
    };
    let (mut lead, mut at, mut n) = (None, 0, 0);
    while let Some(l) = p.lines.get(n) {
        left(out, l.n.saturating_sub(at + 1));
        // The rows of one table together.
        let rows: Vec<Vec<String>> = p.lines[n..].iter().map_while(cells).collect();
        if let Some(columns) = table::columns(&rows, text_w) {
            for (l, row) in p.lines[n..].iter().zip(&rows) {
                if l.n > at + 1 && at >= p.lines[n].n {
                    left(out, l.n - at - 1);
                }
                at = l.n;
                let (first, last) = table::lined(row, &columns);
                line(
                    out,
                    (l, open(l)),
                    (first, last),
                    linker,
                    (text_w, from),
                    &mut lead,
                );
            }
            n += rows.len();
            continue;
        }
        at = l.n;
        n += 1;
        let mut text = read(l, &l.text);
        // The rest of its paragraph runs on, up to a step.
        while let Some(more) = p.lines.get(n) {
            if !more.joined || is_step(more) || is_step(l) || more.n != at + 1 {
                break;
            }
            text = format!("{text} {}", plain(&more.text));
            (at, n) = (more.n, n + 1);
        }
        line(
            out,
            (l, open(l)),
            (String::new(), text),
            linker,
            (text_w, from),
            &mut lead,
        );
    }
    left(out, p.of.saturating_sub(at));
    if p.rest > 0 {
        let said = format!("+{} line{} around this, not shown", p.rest, plural(p.rest));
        let said = Span::styled(cut_cols(&said, text_w), grey);
        out.push(Line::from(vec![Span::raw(blank()), said]));
    }
    lead
}

/// The line `l` of a passage, as `(first, text)`: `first` stays before the text where that wraps.
/// `open`: what it wants is not settled.
fn line(
    out: &mut CardLines,
    (l, open): (&TodoLine, bool),
    (first, text): (String, String),
    linker: Linker,
    (text_w, at): (usize, usize),
    lead: &mut Option<usize>,
) {
    if l.over || is_step(l) {
        lead.get_or_insert(out.len());
    }
    let deep = (l.deep as usize).min(8).min(text_w / 4);
    let (mark, style) = match is_step(l) {
        true => (STEP, Style::new()),
        false => ("  ", Style::new().fg(GREY)),
    };
    if is_step(l) {
        out.steps.push(out.len());
    }
    let used = first.width();
    let mut row = vec![
        Span::raw(" ".repeat(at + deep)),
        Span::styled(mark.to_owned(), Style::new().fg(GREY)),
        Span::styled(first, style),
    ];
    let next = Span::raw(" ".repeat(at + deep + STEP.width() + used));
    let mut room = text_w.saturating_sub(deep + used).max(8);
    let mut next = vec![next];
    if open {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        row.push(Span::styled("not settled", bold));
        row.push(Span::styled(" · ", Style::new().fg(GREY)));
        let wide = "not settled · ".width();
        next.push(Span::raw(" ".repeat(wide)));
        room = room.saturating_sub(wide).max(8);
    }
    if !l.code {
        out.wrapped(row, next, &text, linker, room, None, style);
        return;
    }
    // Code opens nothing and is read as it is.
    let mut row = Some(row);
    for t in code_rows(&as_written(&text), room) {
        let mut spans = row.take().unwrap_or_else(|| next.clone());
        spans.push(Span::styled(t, style));
        out.push(Line::from(spans));
    }
}
