//! The page on the screen: its lines scrolled to where the cursor is, the field, and the line that
//! says what the keys do.

use std::time::Instant;

use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::allow::Drawn;
use super::super::app::{within, App};
use super::super::images;
use super::super::input::Input;
use super::super::ui::{grey, AMBER, LAVENDER, RED};
use super::keys::Typing;
use super::rows::{self, Builder, Part, Row, NARROW, SMALL, WIDE};
use super::{data, levels, links, Key, Page, Spot, SAID_FOR};

/// The most rows of the field.
const FIELD: usize = 6;

/// The page as it is drawn.
pub struct Layout {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) cursor: Option<(usize, usize)>,
    /// What each row of the window is.
    pub spots: Vec<Option<Spot>>,
    /// The paths in sight that are links ([`links`]).
    pub links: Vec<super::super::ui::Link>,
    pub(super) shown: (usize, usize),
    pub(super) rows: Vec<Row>,
    /// Rows under those that never scroll away.
    pub(super) after: Vec<Row>,
    /// What of a set-up's page is in view.
    pub(super) saw: Option<super::setup::Saw>,
    /// A script has the whole window: how many of the rows are the script's.
    pub(super) reads: Option<usize>,
    /// The open prompt, as it is among them.
    pub(super) prompt: Option<Drawn>,
    pub(super) now: Instant,
}

/// The server's clock, `now_ms` being this computer's.
fn server_time(page: &Page, now_ms: u64) -> u64 {
    page.read.as_ref().map_or(now_ms, |r| {
        r.now.saturating_add(now_ms.saturating_sub(r.at))
    })
}

/// The page in a window of `area`.
pub fn layout(app: &App, area: Rect, now: Instant, now_ms: u64) -> Option<Layout> {
    let page = app.lists.page.as_ref()?;
    if let Some(r) = &page.scripts.reader {
        return Some(read_script(app, page, r, area, now, now_ms));
    }
    let (width, height) = (area.width as usize, area.height as usize);
    let at = server_time(page, now_ms);
    if let Some(how) = page.setting_up() {
        return Some(super::setup::layout(app, page, how, area, now, at));
    }
    let (field, field_cursor) = field(page, width, height);
    let failed = failed(page, width);
    let bottom = bottom(app, page, width, now);
    let rules = if height < SMALL { 1 } else { 2 };
    let tray = rows::tray(app, page, width, at);
    let foot = field.len() + rules + bottom.len() + failed.len() + usize::from(tray.is_some());
    let room = height.saturating_sub(2 + foot);
    let (head, rows, prompt, urls) = match &page.read {
        Some(read) => {
            let mut b = Builder::new(app, page, read, (width, room, height), now, at);
            let head = rows::head(page, read, b.counts(), width);
            let (rows, prompt, urls) = b.build();
            (head, rows, prompt, urls)
        }
        None => {
            let head = Line::styled("assistant", grey());
            (head, loading(page), None, Vec::new())
        }
    };
    let top = scroll(page, &rows, room);
    page.view.size.set((area.width, area.height));

    let mut lines = vec![head, rows::trouble(app, page, width)];
    let mut spots = vec![None, None];
    let mut cursor = None;
    for r in rows.iter().skip(top).take(room) {
        if let Some(col) = r.cursor {
            cursor = Some((lines.len(), col));
        }
        lines.push(r.line.clone());
        spots.push(r.spot.clone());
    }
    let mut shown = (top, (top + room).min(rows.len()));
    // No heading at the end, away from what it is of.
    if shown.1 < rows.len() {
        while shown.1 > top && (rows[shown.1 - 1].heads || rows[shown.1 - 1].line.width() == 0) {
            shown.1 -= 1;
        }
        lines.truncate(2 + shown.1 - top);
        spots.truncate(2 + shown.1 - top);
    }
    let end = height.saturating_sub(foot);
    lines.resize(end, Line::default());
    lines.extend(failed);
    lines.push(rows::rule(width, &below(page, &rows, shown)));
    lines.extend(tray);
    if let Some((line, col)) = field_cursor {
        cursor = Some((lines.len() + line, col));
    }
    lines.extend(field);
    if height >= SMALL {
        lines.push(rows::rule(width, ""));
    }
    lines.extend(bottom);
    spots.resize(height, None);
    let links = links::take(app, &mut lines, &urls, width);
    Some(Layout {
        links,
        lines,
        cursor,
        spots,
        shown,
        rows,
        reads: None,
        after: Vec::new(),
        saw: None,
        prompt,
        now,
    })
}

/// All of a script, over the whole window: its rows as far as they were scrolled to.
fn read_script(
    app: &App,
    page: &Page,
    r: &super::script::Reader,
    area: Rect,
    now: Instant,
    now_ms: u64,
) -> Layout {
    let (width, height) = (area.width as usize, area.height as usize);
    page.view.size.set((area.width, area.height));
    let title = vec![
        Span::styled(
            format!("The script for “{}”", super::super::model::plain(&r.step)),
            Style::new()
                .fg(Color::White)
                .add_modifier(ratatui::style::Modifier::BOLD),
        ),
        Span::styled(format!(", {} lines", r.lines()), grey()),
    ];
    let mut lines = vec![rows::ends(title, Vec::new(), width), Line::default()];
    let room = height.saturating_sub(4);
    let at = server_time(page, now_ms);
    let (all, its) = match &page.read {
        Some(read) => {
            Builder::new(app, page, read, (width, room, height), now, at).all_of_script(r)
        }
        None => (Vec::new(), 0),
    };
    let top = r.top.get().min(all.len().saturating_sub(room));
    r.top.set(top);
    let end = (top + room).min(all.len());
    r.ends.set(end == all.len());
    lines.extend(all[top..end].iter().cloned());
    lines.resize(height.saturating_sub(2), Line::default());
    let rest = its.saturating_sub(end);
    let below = match rest {
        0 if end < all.len() => "its end".to_owned(),
        0 => String::new(),
        1 => "1 more row".to_owned(),
        n => format!("{n} more lines"),
    };
    lines.push(rows::rule(width, &below));
    let said = page.note.as_ref();
    let said = said.filter(|(_, at)| within(Some(*at), now, SAID_FOR));
    lines.push(match said {
        Some((text, _)) => Line::styled(format!("  {text}"), Style::new().fg(Color::White)),
        None => super::script::reader_foot(r, width),
    });
    Layout {
        links: Vec::new(),
        lines,
        cursor: None,
        spots: vec![None; height],
        shown: (top, end),
        rows: Vec::new(),
        reads: Some(its),
        after: Vec::new(),
        saw: None,
        prompt: None,
        now,
    }
}

/// Draw it, and note what was in view.
pub fn paint(frame: &mut Frame, app: &App, l: Layout) {
    let area = frame.area();
    if let (Some(its), Some(page)) = (l.reads, &app.lists.page) {
        super::script::was_in_view(page, l.shown, its);
        app.ask_drew(None, l.now);
        return frame.render_widget(Paragraph::new(l.lines), area);
    }
    if let Some((line, col)) = l.cursor.filter(|(line, _)| *line < area.height as usize) {
        let x = (area.x + col as u16).min(area.right().saturating_sub(1));
        frame.set_cursor_position((x, area.y + line as u16));
    }
    if let Some(page) = &app.lists.page {
        let mut spots: Vec<(Spot, bool)> = Vec::new();
        let mut group = None;
        for r in l.rows.iter().chain(&l.after) {
            if let Some(s) = &r.spot {
                if spots.last().is_none_or(|(last, _)| last != s) {
                    let its = Some((r.part, r.group));
                    spots.push((s.clone(), group != its));
                    group = its;
                }
            }
        }
        if let Some(i) = spots.iter().position(|(s, _)| *s == page.at) {
            page.view.index.set(i);
            let (before, after) = (&spots[..i], &spots[i + 1..]);
            let near = after.iter().chain(before.iter().rev()).map(|(s, _)| s);
            let near = near.filter(|s| s.is_row()).cloned().collect();
            page.view.trail.replace(near);
        }
        page.view.spots.replace(spots);
        levels::was_read(page, &l.rows, l.shown);
        if let Some(saw) = l.saw {
            page.setup.saw(saw);
        }
        // It was read only where all of it was in sight, with what it is for.
        let its = |r: &Row| r.spot.as_ref().and_then(open_of) == page.open && page.open.is_some();
        let whole = l
            .rows
            .iter()
            .position(its)
            .zip(l.rows.iter().rposition(its));
        let whole = whole.is_some_and(|(a, b)| a >= l.shown.0 && b < l.shown.1);
        app.ask_drew(l.prompt.as_ref().filter(|_| whole), l.now);
        let in_view = l.rows[l.shown.0..l.shown.1].iter();
        page.view
            .seen
            .borrow_mut()
            .extend(in_view.filter_map(|r| r.seen));
    }
    frame.render_widget(Paragraph::new(l.lines), area);
}

fn loading(page: &Page) -> Vec<Row> {
    let (text, style) = match &page.trouble {
        Some(why) => (format!("{why} Enter tries again."), Style::new().fg(AMBER)),
        None => ("reading the list…".to_owned(), grey()),
    };
    vec![Row {
        line: Line::styled(format!("  {text}"), style),
        spot: None,
        part: Part::Needs,
        group: 0,
        cursor: None,
        seen: None,
        heads: false,
    }]
}

/// The first of `rows` in the window: the cursor's row stays at its height there whatever comes in
/// above it, and moves only as far as it has to.
pub(super) fn scroll(page: &Page, rows: &[Row], room: usize) -> usize {
    let view = &page.view;
    let jumped = view.jumped.take();
    let unfolds = view.unfolds.take();
    let last = rows.len().saturating_sub(room);
    let its = |spot: &Spot| {
        let from = rows.iter().position(|r| r.spot.as_ref() == Some(spot))?;
        let more = rows[from..]
            .iter()
            .take_while(|r| r.spot.as_ref() == Some(spot));
        Some((from, from + more.count()))
    };
    let Some((from, to)) = its(&page.at) else {
        let top = view.top.get().min(last);
        view.top.set(top);
        return top;
    };
    let mut top = view.top.get();
    let anchor = view.anchor.borrow().clone();
    if let Some((_, y)) = anchor.filter(|(spot, _)| *spot == page.at) {
        top = (from as isize - y).max(0) as usize;
    }
    if jumped {
        top = from.saturating_sub(room / 2);
    }
    if !view.loose.get() {
        let show = |top: &mut usize, from: usize, to: usize| {
            if to > *top + room {
                *top = to - room;
            }
            // The start of what is too long.
            if from < *top {
                *top = from;
            }
        };
        // All of what is open, where there is room for it.
        let open = open_of(&page.at).and_then(|open| {
            let is = |r: &Row| r.spot.as_ref().and_then(open_of).as_ref() == Some(&open);
            Some((rows.iter().position(is)?, rows.iter().rposition(is)? + 1))
        });
        if let Some((from, to)) = open {
            show(&mut top, from, to);
        }
        if unfolds {
            let group = (rows[from].part, rows[from].group);
            let its = rows[from..]
                .iter()
                .take_while(|r| (r.part, r.group) == group);
            show(&mut top, from, from + its.count());
        }
        // What is over it says what it is.
        let over = rows[..from].iter().rev().take(2);
        let over = over.take_while(|r| r.spot.is_none()).count();
        let tall = to - from + over > room;
        let from = match tall || from < top + over {
            true => from - over,
            false => from,
        };
        show(&mut top, from, to.max(from + 1));
    }
    let top = top.min(last);
    let y = its(&page.at).map_or(0, |(from, _)| from as isize - top as isize);
    view.top.set(top);
    view.anchor.replace(Some((page.at.clone(), y)));
    top
}

/// The open thing that a place in it belongs to.
pub(super) fn open_of(spot: &Spot) -> Option<super::Open> {
    use super::Open::{Decision, Levels, Question, Request, Rule};
    match spot {
        Spot::Question(k) | Spot::Pictures(k) | Spot::All(k) | Spot::Copy(k) => {
            Some(Question(k.clone()))
        }
        Spot::Choice(k, _) | Spot::Step(k, _) | Spot::Read(k, _) => Some(Question(k.clone())),
        Spot::Script(n) | Spot::Wrote(n) | Spot::New(n) => Some(Question(Key::Change(*n))),
        Spot::Request(n) | Spot::Tell(n) | Spot::On(n, _) | Spot::Link(n, _) => Some(Request(*n)),
        Spot::Drop(n) | Spot::DropYes(n) | Spot::DropNo(n) => Some(Request(*n)),
        Spot::Fine(n) | Spot::Missing(n) => Some(Request(*n)),
        Spot::Decision(n) | Spot::Undo(n) | Spot::UndoYes(n) | Spot::UndoNo(n) => {
            Some(Decision(*n))
        }
        Spot::Again(n, _) => Some(Decision(*n)),
        Spot::Level(a, _) => Some(Levels(*a)),
        Spot::Rule(n) | Spot::EndRule(n) => Some(Rule(*n)),
        _ => None,
    }
}

/// What is under the window, in a few words.
fn below(page: &Page, rows: &[Row], (top, end): (usize, usize)) -> String {
    let rest = &rows[end..];
    let wide = usize::from(page.view.size.get().0) >= WIDE;
    let mut out = Vec::new();
    let open = |r: &Row| page.open.is_some() && r.spot.as_ref().and_then(open_of) == page.open;
    let more = page.open_question().is_some() && rest.iter().any(open);
    if more {
        out.push("more of this question".to_owned());
    }
    let rest: Vec<&Row> = rest.iter().filter(|r| !(more && open(r))).collect();
    // One that is in view goes on.
    let seen = parts(rows[top..end].iter());
    let its = parts(rest.into_iter());
    let goes_on = |p: &String| seen.contains(p) && p != "for you";
    // With little room it names what nothing else shows, if there is any.
    let brief = !wide && its.iter().any(|p| !goes_on(p));
    for p in its.into_iter().filter(|p| !(brief && goes_on(p))) {
        out.push(match p == "for you" || goes_on(&p) {
            true => format!("more {p}"),
            false => p,
        });
    }
    let all = out.join(" · ");
    match wide && !all.is_empty() {
        true => format!("opt+↓ next part: {all}"),
        false => all,
    }
}

/// The parts of the page that `rows` are of, by their names.
fn parts<'a>(rows: impl Iterator<Item = &'a Row>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in rows.filter(|r| r.spot.is_some()) {
        let Some(name) = r.part.name() else { continue };
        if out.last().is_none_or(|l| l != name) {
            out.push(name.to_owned());
        }
    }
    out
}

/// Why something was not sent, over the field.
pub(super) fn failed(page: &Page, width: usize) -> Vec<Line<'static>> {
    let Some(why) = &page.words.failed else {
        return Vec::new();
    };
    let lines = super::super::model::wrap(why, width.saturating_sub(4));
    let style = Style::new().fg(RED);
    let lines = lines.into_iter().take(3);
    lines
        .map(|l| Line::styled(format!("  {l}"), style))
        .collect()
}

/// The field, and where the terminal's cursor is in it.
fn field(page: &Page, width: usize, height: usize) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
    let typing = page.typing();
    let input = match &typing {
        Typing::Find => page.find.as_ref().unwrap_or(&page.words.field),
        _ => &page.words.field,
    };
    let hint = |text: String| {
        let text = super::super::news::cut(&text, width.saturating_sub(2));
        vec![Line::from(vec![
            Span::styled("❯ ", grey()),
            Span::styled(text, grey()),
        ])]
    };
    let elsewhere = match &typing {
        Typing::Own(_) => Some("you are typing in the question above".to_owned()),
        Typing::Tell(_) => Some("you are typing about the request above".to_owned()),
        Typing::Rule(_) => Some("you are typing how to decide above".to_owned()),
        Typing::Limit => Some("you are typing the limit above".to_owned()),
        Typing::Field | Typing::Find => None,
    };
    let begun = page.typed().is_some();
    if let Some(text) = elsewhere.filter(|_| input.is_empty() && begun) {
        return (hint(text), None);
    }
    let on = matches!(typing, Typing::Field | Typing::Find);
    if input.is_empty() {
        let text = match (&typing, width < NARROW) {
            (Typing::Find, _) => "type what to find",
            (_, true) => "a wish, an idea or a question",
            (_, false) => "a wish, an idea or a question for the assistant",
        };
        return (hint(text.to_owned()), on.then_some((0, 2)));
    }
    let (lines, at) = written(input, width);
    let most = FIELD.min((height / 4).max(1));
    let skip = (at.0 + 1).saturating_sub(most);
    let lines = lines.into_iter().skip(skip).take(most).collect();
    (lines, on.then_some((at.0 - skip, at.1)))
}

fn written(input: &Input, width: usize) -> (Vec<Line<'static>>, (usize, usize)) {
    let chars: Vec<char> = input.text.chars().collect();
    let rows = input.rows(super::super::ui::input_room(width as u16));
    let cursor = input.cursor.min(chars.len());
    let line = rows.iter().rposition(|(a, _)| *a <= cursor).unwrap_or(0);
    let lines = rows.iter().enumerate().map(|(i, (a, b))| {
        let lead = if i == 0 { "❯ " } else { "  " };
        let text: String = chars[*a..*b].iter().collect();
        let mut spans = vec![Span::styled(lead, grey())];
        spans.extend(images::tag_spans(&text, Style::new()));
        Line::from(spans)
    });
    (lines.collect(), (line, 2 + cursor - rows[line].0))
}

/// What `enter` and `esc` do now, in the longest words there is room for.
fn bottom(app: &App, page: &Page, width: usize, now: Instant) -> Vec<Line<'static>> {
    if let Some((name, machine)) = &app.opening {
        let text = format!("  Opening {name} on {machine}…");
        return vec![Line::styled(text, Style::new().fg(LAVENDER))];
    }
    if let Some((text, _)) = page
        .note
        .as_ref()
        .filter(|(_, at)| within(Some(*at), now, SAID_FOR))
    {
        let text = Span::styled(format!("  {text}"), Style::new().fg(Color::White));
        let (long, short) = page.esc_says();
        let fits = |t: &String| text.width() + t.width() + 4 <= width;
        let back = [long, short].into_iter().find(fits).unwrap_or_default();
        if back.is_empty() {
            return vec![Line::from(text)];
        }
        let back = vec![Span::styled(format!("{back} "), grey())];
        return vec![rows::ends(vec![text], back, width)];
    }
    if let Some(said) = super::super::ui::status_lines(app, now, width) {
        return said;
    }
    let esc = page.esc_says();
    let (long, short) = (page.keys_say(app, false), page.keys_say(app, true));
    // In between, only what stands last is shortened: the first says what `enter` does.
    let mut some = long.clone();
    let arrow = (1..some.len()).find(|i| some[*i].starts_with("→ opens"));
    arrow.map(|i| some.remove(i));
    if let (true, Some(last), Some(brief)) = (some.len() > 1, some.last_mut(), short.last()) {
        last.clone_from(brief);
    }
    // Then the one before it too, where `→ or enter` takes more room.
    let mut less = some.clone();
    let opens = less.iter().any(|w| w == "→ or enter opens it");
    if opens && less.len() > 2 && less.len() == short.len() {
        let i = less.len() - 2;
        less[i].clone_from(&short[i]);
    }
    // Before `→` goes unsaid, it is said without the session's name.
    let brief = arrow.map(|i| {
        let mut all = some.clone();
        all.insert(i, "→ its session".into());
        (all, esc.1.clone())
    });
    let fewer = (1..=short.len())
        .rev()
        .map(|n| (short[..n].to_vec(), esc.1.clone()));
    // Where the way into the session stands last, it stays.
    let way = long.last().is_some_and(|w| w.starts_with("→"));
    let whole = way.then(|| (long.clone(), esc.1.clone()));
    let tiers = [(long, esc.0)]
        .into_iter()
        .chain(whole)
        .chain(brief)
        .chain([(some, esc.1.clone()), (less, esc.1.clone())])
        .chain(fewer);
    for (left, right) in tiers {
        let left = format!("  {}", left.join(" · "));
        if left.width() + right.width() + 4 <= width {
            let style = match page.sure {
                Some(_) => Style::new().fg(Color::White),
                None => grey(),
            };
            let left = vec![Span::styled(left, style)];
            let right = vec![Span::styled(format!("{right} "), grey())];
            return vec![rows::ends(left, right, width)];
        }
    }
    vec![Line::styled(format!("  {}", short[0]), grey())]
}

impl Page {
    /// The session's name that `→` opens from here.
    pub fn leads_to(&self, app: &App) -> Option<(String, String)> {
        let read = self.read.as_ref()?;
        let named = |id: &str| {
            let s = data::session(app, id)?;
            Some((s.info.session_id.clone(), read.short(&s.info.name)))
        };
        let on = |n: u64| {
            let s = data::on(app, read, Some(n))?;
            named(&s.info.session_id)
        };
        let there = |k: &Key| self.rows.iter().any(|r| r.key == *k);
        match &self.at {
            // Its row has left: nothing on the screen says where it would lead.
            Spot::Question(k) if !matches!(k, Key::Change(_)) && !there(k) => None,
            Spot::Question(k)
            | Spot::Pictures(k)
            | Spot::All(k)
            | Spot::Copy(k)
            | Spot::Step(k, _)
            | Spot::Read(k, _)
            | Spot::Choice(k, _) => match k {
                Key::Asked(n) => on(read.whole.questions.get(n)?.request?),
                Key::Change(n) => named(&read.whole.changes.get(n)?.by.as_ref()?.id),
                k => named(k.session()?),
            },
            Spot::Script(n) | Spot::Wrote(n) | Spot::New(n) => {
                named(&read.whole.changes.get(n)?.by.as_ref()?.id)
            }
            Spot::On(_, id) | Spot::Session(id) => named(id),
            Spot::Request(n) | Spot::Tell(n) | Spot::Link(n, _) | Spot::Drop(n) => on(*n),
            Spot::Fine(n) | Spot::Missing(n) => on(*n),
            _ => None,
        }
    }
}
