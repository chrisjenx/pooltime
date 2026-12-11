//! Drawing the screen: a copy of Claude Code's agent view with a machine tag added.

use std::time::Instant;

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use ratatui::Frame;

use super::app::{App, Pointer};
use super::model::{
    age, badge_rgb, counts, glyph, pad, pr_cell, pr_tone, row_age, scroll_offset, state_label,
    summary, truncate, Entry, Head, PrTone, ViewMode,
};
use crate::fleet::proto::{FleetSession, PrInfo, SessionState};

pub const ORANGE: Color = Color::Rgb(215, 119, 87);
pub const GREY: Color = Color::Rgb(0x99, 0x99, 0x99);
pub const DARK_GREY: Color = Color::Rgb(0x66, 0x66, 0x66);
pub const LAVENDER: Color = Color::Rgb(0xb1, 0xb9, 0xf9);
/// The background of the row under the mouse pointer.
const HOVER: Color = Color::Rgb(0x30, 0x30, 0x30);
pub const AMBER: Color = Color::Rgb(0xff, 0xc1, 0x07);
pub const GREEN: Color = Color::Rgb(0x4e, 0xba, 0x65);
pub const RED: Color = Color::Rgb(0xe5, 0x53, 0x4b);
pub const PURPLE: Color = Color::Rgb(0xaf, 0x87, 0xff);
pub const ROSE: Color = Color::Rgb(0xff, 0x6b, 0x80);
const NAME_MAX: usize = 50;
const AGE_WIDTH: usize = 3;
const HEAD_HEIGHT: u16 = 5;
const HELP_ROWS: u16 = 4;
const INPUT_MAX_LINES: usize = 6;
const PLACEHOLDER: &str = "describe a task for a new session";
const ARMED: &str = "ctrl+x again to remove";
const SUGGESTIONS_SHOWN: usize = 12;
/// Narrowest the name column gets; it widens to the longest name shown, up to half the width.
const SUGGESTION_LABEL: usize = 16;

fn grey() -> Style {
    Style::new().fg(GREY)
}

fn glyph_style(state: SessionState) -> Style {
    Style::new().fg(match state {
        SessionState::Blocked => AMBER,
        SessionState::Failed => RED,
        SessionState::Done => GREEN,
        SessionState::Stopped | SessionState::Working | SessionState::Unknown => GREY,
    })
}

fn tone_color(tone: PrTone) -> Color {
    match tone {
        PrTone::Merged => PURPLE,
        PrTone::Attention => AMBER,
        PrTone::Passing => GREEN,
        PrTone::Muted => GREY,
    }
}

fn counts_line(app: &App) -> String {
    let c = counts(&app.snap);
    format!(
        "{} awaiting input · {} working · {} completed",
        c.blocked, c.working, c.completed
    )
}

fn header(app: &App) -> Vec<Line<'static>> {
    let logo = Style::new().fg(ORANGE);
    let placement = match app.placement() {
        Some(m) => format!("on {m}"),
        None => "placed automatically".to_owned(),
    };
    let mut version = format!(" · pooltime v{}", env!("CARGO_PKG_VERSION"));
    if let Some(cc) = app.cc_version() {
        let cc = cc.strip_suffix(" (Claude Code)").unwrap_or(cc);
        version.push_str(&format!(" · Claude Code v{cc}"));
    }
    vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(" ▐▛███▛█   ", logo),
            Span::styled(
                "Claude Code fleet",
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(version, grey()),
        ]),
        Line::from(vec![
            Span::styled("▝▜██████▀  ", logo),
            Span::styled(format!("New sessions: {placement}"), grey()),
        ]),
        Line::from(vec![
            Span::styled(" ▝▝   ▝▝   ", logo),
            Span::styled(counts_line(app), grey()),
        ]),
        Line::raw(""),
    ]
}

fn name_style(s: &FleetSession, selected: bool) -> Style {
    match s.info.color.as_deref().and_then(badge_rgb) {
        Some((r, g, b)) => Style::new().fg(Color::Rgb(0, 0, 0)).bg(Color::Rgb(r, g, b)),
        None if selected => Style::new().fg(LAVENDER),
        None => grey(),
    }
}

fn pr_span(prs: &[PrInfo], width: usize) -> Vec<Span<'static>> {
    let text = pr_cell(prs);
    let color = match prs {
        [one] => tone_color(pr_tone(one)),
        _ => GREY,
    };
    let fill = width.saturating_sub(text.chars().count());
    vec![
        Span::raw(" ".repeat(fill + 2)),
        Span::styled(text, Style::new().fg(color)),
    ]
}

/// The tail of `text` that fits `width`, led by `…` when cut (a name being renamed keeps its
/// end, where the cursor is, in view).
fn tail(text: &str, width: usize) -> String {
    let n = text.chars().count();
    if n <= width {
        return text.to_owned();
    }
    let keep = width.saturating_sub(1);
    format!("…{}", text.chars().skip(n - keep).collect::<String>())
}

struct RowState<'a> {
    selected: bool,
    cursor: bool,
    armed: bool,
    renaming: Option<&'a str>,
}

fn row(s: &FleetSession, st: &RowState, cols: &Cols, app: &App, now_ms: u64) -> Line<'static> {
    let name = match st.renaming {
        Some(text) => tail(text, cols.name),
        None => truncate(&s.info.name, cols.name),
    };
    let name_style = if st.renaming.is_some() {
        Style::new().fg(LAVENDER)
    } else {
        name_style(s, st.selected)
    };
    let (text, text_style) = if st.armed {
        (ARMED.to_owned(), Style::new().fg(ROSE))
    } else if app.mode == ViewMode::Folder {
        (format!("{} · {}", state_label(&s.info), summary(s)), grey())
    } else {
        (summary(s), grey())
    };
    let mut spans = vec![
        Span::styled(
            if st.cursor { "❯ " } else { "  " },
            Style::new().fg(LAVENDER),
        ),
        Span::styled(
            format!("{} ", glyph(&s.info, app.tick)),
            glyph_style(s.info.state),
        ),
        Span::styled(name.clone(), name_style),
        Span::raw(" ".repeat(cols.name.saturating_sub(name.chars().count()) + 2)),
        Span::styled(
            pad(&truncate(&text, cols.summary), cols.summary),
            text_style,
        ),
    ];
    if cols.machine > 0 {
        spans.push(Span::styled(
            format!("  {:>w$}", s.machine, w = cols.machine),
            Style::new().fg(DARK_GREY),
        ));
    }
    if cols.pr > 0 {
        spans.extend(pr_span(&s.info.prs, cols.pr));
    }
    spans.push(Span::styled(
        format!("  {:>w$}", age(now_ms, row_age(&s.info)), w = AGE_WIDTH),
        grey(),
    ));
    Line::from(spans)
}

struct Cols {
    name: usize,
    summary: usize,
    machine: usize,
    pr: usize,
}

fn columns(app: &App, entries: &[Entry], width: usize) -> Cols {
    let sessions: Vec<&FleetSession> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Session(i) => Some(&app.snap.sessions[*i]),
            _ => None,
        })
        .collect();
    let widest = |cell: &dyn Fn(&FleetSession) -> usize| sessions.iter().map(|s| cell(s)).max();
    let name = widest(&|s| s.info.name.chars().count())
        .unwrap_or(0)
        .min(NAME_MAX)
        .min(width / 2);
    let machine = widest(&|s| s.machine.chars().count()).unwrap_or(0);
    let pr = widest(&|s| pr_cell(&s.info.prs).chars().count()).unwrap_or(0);
    let fixed = 4
        + name
        + 2
        + if machine > 0 { machine + 2 } else { 0 }
        + if pr > 0 { pr + 2 } else { 0 }
        + 2
        + AGE_WIDTH;
    Cols {
        name,
        summary: width.saturating_sub(fixed),
        machine,
        pr,
    }
}

/// A PR number on screen, linked to its page (OSC 8, and a click opens it).
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub x: u16,
    pub y: u16,
    pub text: String,
    pub url: String,
    pub fg: Option<Color>,
}

/// Where `#N` sits in `line` (its column and colour), if it does.
fn find_number(line: &Line, number: u64) -> Option<(usize, Option<Color>)> {
    let want = format!("#{number}");
    let mut col = 0;
    for span in &line.spans {
        if span.content == want {
            return Some((col, span.style.fg));
        }
        col += span.width();
    }
    None
}

/// The list as lines, with the row id each line belongs to (for mouse hits).
struct ListView {
    /// (line, column, colour, PR) for each single-PR row.
    links: Vec<(usize, usize, Option<Color>, PrInfo)>,
    lines: Vec<Line<'static>>,
    ids: Vec<Option<String>>,
    selected_line: usize,
    /// Where the renamed name ends, for the terminal cursor: (line, column).
    rename_cursor: Option<(usize, usize)>,
}

fn header_line(h: &Head, selected: bool, cursor: bool) -> Line<'static> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let title = if selected { bold.fg(LAVENDER) } else { bold };
    let mut spans = vec![
        Span::styled(if cursor { "❯ " } else { "  " }, Style::new().fg(LAVENDER)),
        Span::styled(h.title.clone(), title),
    ];
    if h.collapsed {
        spans.push(Span::styled(format!(" {}", h.count), bold.fg(GREY)));
    }
    Line::from(spans)
}

/// Whether the list shows its cursor: not while text is typed into the bottom input.
fn list_has_focus(app: &App) -> bool {
    app.input.is_empty() || app.finding
}

impl ListView {
    fn push(&mut self, line: Line<'static>, id: Option<String>) {
        self.lines.push(line);
        self.ids.push(id);
    }
}

fn list_view(app: &App, width: usize, now_ms: u64) -> ListView {
    let entries = app.entries();
    let cols = columns(app, &entries, width);
    let mut view = ListView {
        lines: Vec::new(),
        ids: Vec::new(),
        selected_line: 0,
        rename_cursor: None,
        links: Vec::new(),
    };
    let now = Instant::now();
    let armed = app.armed(now);
    let focus = list_has_focus(app);
    for m in app.snap.machines.iter().filter(|m| !m.online) {
        view.push(Line::styled(format!("  {} offline", m.name), grey()), None);
    }
    let mut first = view.lines.is_empty();
    for e in &entries {
        match e {
            Entry::Header(h) => {
                if !first {
                    view.push(Line::raw(""), None);
                }
                first = false;
                let id = App::head_id(&h.key);
                let selected = app.selected.as_deref() == Some(id.as_str());
                if selected {
                    view.selected_line = view.lines.len();
                }
                let mut line = header_line(h, selected, selected && focus);
                if !selected && app.hover.as_deref() == Some(id.as_str()) {
                    line.style = Style::new().bg(HOVER);
                }
                view.push(line, Some(id));
            }
            Entry::Session(i) => {
                let s = &app.snap.sessions[*i];
                let id = &s.info.session_id;
                let selected = app.selected.as_deref() == Some(id.as_str());
                if selected {
                    view.selected_line = view.lines.len();
                }
                let renaming = app
                    .renaming
                    .as_ref()
                    .filter(|(rid, _)| rid == id)
                    .map(|(_, name)| name);
                if let Some(name) = renaming {
                    let before: String = name.text.chars().take(name.cursor).collect();
                    let col = 4 + tail(&before, cols.name).chars().count();
                    view.rename_cursor = Some((view.lines.len(), col));
                }
                let st = RowState {
                    selected,
                    cursor: selected && focus,
                    armed: armed.contains(id),
                    renaming: renaming.map(|n| n.text.as_str()),
                };
                let mut line = row(s, &st, &cols, app, now_ms);
                if !selected && app.hover.as_deref() == Some(id.as_str()) {
                    line.style = Style::new().bg(HOVER);
                }
                if let [pr] = s.info.prs.as_slice() {
                    if let Some((col, fg)) =
                        find_number(&line, pr.number).filter(|_| !pr.url.is_empty())
                    {
                        view.links.push((view.lines.len(), col, fg, pr.clone()));
                    }
                }
                view.push(line, Some(id.clone()));
            }
        }
    }
    if entries.is_empty() {
        let text = if !app.connected {
            "  connecting to the fleet server…"
        } else if app.filter().is_empty() {
            "  no sessions yet: describe a task below to start one"
        } else {
            "  nothing matches"
        };
        view.push(Line::styled(text, grey()), None);
    }
    view
}

fn rule(width: u16) -> Line<'static> {
    Line::styled("─".repeat(width as usize), Style::new().fg(DARK_GREY))
}

/// The hint line under the input, as Claude Code words it for each state.
fn footer_text(app: &App, now: Instant) -> String {
    if !app.armed(now).is_empty() {
        return "ctrl+x to confirm".into();
    }
    if app.renaming.is_some() {
        return "enter to save · esc to cancel".into();
    }
    if app.peek {
        return if app.reply.is_empty() {
            "enter to open · space to close · ctrl+x to remove"
        } else {
            "enter to send · esc to close · ctrl+x to remove"
        }
        .into();
    }
    if app.finding {
        return "enter to open · esc to clear".into();
    }
    if app.esc_armed(now) {
        return "esc again to clear".into();
    }
    if app.cleared {
        return "Cleared · ctrl+y to restore".into();
    }
    if !app.input.is_empty() {
        return "enter to create · esc×2 to clear · ctrl+f to find".into();
    }
    if app.mode == ViewMode::Machines {
        return "ctrl+s to switch views · ctrl+o to choose machine · esc to go back".into();
    }
    if let Some(h) = app.selected_head() {
        let fold = if h.collapsed {
            "enter to expand"
        } else {
            "enter to collapse"
        };
        return if h.removable {
            format!("{fold} · ctrl+x to remove all · ? for shortcuts")
        } else {
            format!("{fold} · ? for shortcuts")
        };
    }
    "enter to open · space to reply · ctrl+x to remove · ? for shortcuts".into()
}

fn footer(app: &App, now: Instant) -> Line<'static> {
    if let Some((name, machine)) = &app.opening {
        return Line::from(vec![
            Span::styled(
                format!("  {} ", super::model::spinner(app.tick)),
                Style::new().fg(LAVENDER),
            ),
            Span::styled(
                format!("Opening {name} on {machine}…"),
                Style::new().fg(LAVENDER),
            ),
        ]);
    }
    if let Some(st) = app.status_now(now) {
        let style = if st.error {
            Style::new().fg(RED)
        } else {
            grey()
        };
        return Line::styled(format!("  {}", st.text), style);
    }
    if !app.connected {
        return Line::styled("  reconnecting…", Style::new().fg(AMBER));
    }
    Line::styled(format!("  {}", footer_text(app, now)), grey())
}

/// Claude Code's shortcut table (3 rows of 4), our additions folded in where it has room.
fn help_cells(app: &App) -> [&'static str; 16] {
    let pin = match app.selected_session() {
        Some(s) if s.info.pinned => "ctrl+t to unpin",
        _ => "ctrl+t to pin",
    };
    [
        "shift+↑/↓ to reorder",
        "opt+↑/↓ to jump groups",
        "@ to mention",
        "ctrl+x to remove",
        "ctrl+r to rename",
        "ctrl+s to switch views",
        pin,
        "esc to quit",
        "ctrl+f to find",
        "ctrl+j for newline",
        "opt+1-9 to open",
        "? to close",
        "ctrl+o to choose machine",
        "ctrl+] to leave a session",
        "ctrl+v to paste an image",
        "",
    ]
}

fn help_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let cells = help_cells(app);
    let widths: Vec<usize> = (0..4)
        .map(|c| {
            (0..HELP_ROWS as usize)
                .map(|r| cells[r * 4 + c].chars().count())
                .max()
                .unwrap_or(0)
                + 4
        })
        .collect();
    (0..HELP_ROWS as usize)
        .map(|r| {
            let mut line = String::from("  ");
            for c in 0..4 {
                line.push_str(&pad(cells[r * 4 + c], widths[c]));
            }
            Line::styled(truncate(line.trim_end(), width), grey())
        })
        .collect()
}

/// `text` word-wrapped to `width`, with `inline code` spans bold and the backticks dropped.
fn wrap_code(text: &str, width: usize) -> Vec<Line<'static>> {
    let mut cells: Vec<(char, bool)> = Vec::new();
    let mut bold = false;
    for c in text.chars() {
        if c == '`' {
            bold = !bold;
        } else {
            cells.push((c, bold));
        }
    }
    let width = width.max(1);
    let mut lines: Vec<Vec<(char, bool)>> = vec![Vec::new()];
    let mut words = cells
        .split(|(c, _)| c.is_whitespace())
        .filter(|w| !w.is_empty());
    for word in words.by_ref() {
        for chunk in word.chunks(width) {
            let cur = lines.last_mut().expect("one line exists");
            if !cur.is_empty() && cur.len() + 1 + chunk.len() > width {
                lines.push(chunk.to_vec());
            } else {
                if let Some(&(_, prev_bold)) = cur.last() {
                    cur.push((' ', prev_bold && chunk[0].1));
                }
                cur.extend_from_slice(chunk);
            }
        }
    }
    lines
        .into_iter()
        .map(|cells| styled_cells(&cells))
        .collect()
}

fn styled_cells(cells: &[(char, bool)]) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_bold = false;
    for &(c, b) in cells {
        if b != run_bold && !run.is_empty() {
            spans.push(run_span(std::mem::take(&mut run), run_bold));
        }
        run_bold = b;
        run.push(c);
    }
    if !run.is_empty() {
        spans.push(run_span(run, run_bold));
    }
    Line::from(spans)
}

fn run_span(text: String, bold: bool) -> Span<'static> {
    if bold {
        Span::styled(text, Style::new().add_modifier(Modifier::BOLD))
    } else {
        Span::raw(text)
    }
}

fn pr_line(pr: &PrInfo, width: usize) -> Line<'static> {
    let color = Style::new().fg(tone_color(pr_tone(pr)));
    let num = format!("#{}", pr.number);
    let state = pr.state.clone();
    let room = width.saturating_sub(num.chars().count() + state.chars().count() + 2);
    let title = truncate(&pr.title, room);
    let fill = room.saturating_sub(title.chars().count());
    Line::from(vec![
        Span::styled(num, color),
        Span::raw(format!(" {title}")),
        Span::raw(" ".repeat(fill + 1)),
        Span::styled(state, color),
    ])
}

/// What the peek box shows above the reply line.
fn peek_body(s: &FleetSession, width: usize) -> Vec<Line<'static>> {
    let text = match summary(s) {
        t if t.is_empty() => s.info.name.clone(),
        t => t,
    };
    let mut lines = wrap_code(&text, width);
    for pr in &s.info.prs {
        lines.push(pr_line(pr, width));
    }
    lines
}

fn peek_block() -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DARK_GREY))
        .padding(Padding::horizontal(1))
}

fn render_peek(frame: &mut Frame, area: Rect, s: &FleetSession, app: &App) {
    let block = peek_block();
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (lines, (line, col)) = reply_lines(app, inner.width);
    let [text, _gap, reply] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(lines.len() as u16),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(peek_body(s, inner.width as usize)), text);
    frame.render_widget(Paragraph::new(lines), reply);
    let x = reply.x + col as u16;
    frame.set_cursor_position((
        x.min(reply.right().saturating_sub(1)),
        reply.y + line as u16,
    ));
}

/// The peek box's reply line, wrapped like the bottom input.
fn reply_lines(app: &App, width: u16) -> (Vec<Line<'static>>, (usize, usize)) {
    if app.reply.is_empty() {
        let line = Line::from(vec![
            Span::styled("❯ ", grey()),
            Span::styled("reply", grey()),
        ]);
        return (vec![line], (0, 2));
    }
    wrapped("❯ ", &app.reply, width)
}

/// The bottom input's lines (ctrl+j adds lines, long ones wrap at `width`) and where its cursor
/// is: (line, column).
fn input_lines(app: &App, width: u16) -> (Vec<Line<'static>>, (usize, usize)) {
    let (prefix, input) = if app.finding {
        ("⌕ ", &app.filter_text)
    } else {
        ("❯ ", &app.input)
    };
    if input.is_empty() {
        let hint = if app.finding {
            "name or summary · s:state · n:name"
        } else {
            PLACEHOLDER
        };
        let line = Line::from(vec![
            Span::styled(prefix, grey()),
            Span::styled(hint, grey()),
        ]);
        return (vec![line], (0, 2));
    }
    wrapped(prefix, input, width)
}

/// `input` after `prefix`, its lines wrapped at `width`, and where its cursor is: (line, column).
fn wrapped(
    prefix: &'static str,
    input: &super::input::Input,
    width: u16,
) -> (Vec<Line<'static>>, (usize, usize)) {
    let room = (width as usize).saturating_sub(3).max(1);
    let chars: Vec<char> = input.text.chars().collect();
    let mut rows: Vec<(usize, usize)> = Vec::new();
    let mut at = 0;
    for logical in input.text.split('\n') {
        let len = logical.chars().count();
        rows.extend(
            wrap_row(&chars[at..at + len], room)
                .into_iter()
                .map(|(a, b)| (at + a, at + b)),
        );
        at += len + 1;
    }
    // The cursor sits on the last row starting at or before it.
    let cursor = input.cursor.min(chars.len());
    let cur_line = rows.iter().rposition(|(a, _)| *a <= cursor).unwrap_or(0);
    let cur_col = 2 + cursor - rows[cur_line].0;
    let lines = rows
        .iter()
        .enumerate()
        .map(|(n, (a, b))| {
            let lead = if n == 0 {
                Span::styled(prefix, grey())
            } else {
                Span::raw("  ")
            };
            Line::from(vec![
                lead,
                Span::raw(chars[*a..*b].iter().collect::<String>()),
            ])
        })
        .collect();
    (lines, (cur_line, cur_col))
}

/// Row ranges of one line wrapped at `room` characters, breaking after a space where it can.
fn wrap_row(line: &[char], room: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    while line.len() - start > room {
        let hard = start + room;
        let cut = line[start..hard]
            .iter()
            .rposition(|c| *c == ' ')
            .map_or(hard, |i| start + i + 1);
        out.push((start, cut));
        start = cut;
    }
    out.push((start, line.len()));
    out
}

/// Completions above the prompt, as Claude Code lists them: the picked one marked `❯`, the
/// window following it, `↓ N more` when the list goes on.
fn suggestion_lines(
    list: &[super::model::Suggestion],
    picked: usize,
    more: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let start = picked.saturating_sub(SUGGESTIONS_SHOWN - 1);
    let shown = &list[start.min(list.len())..(start + SUGGESTIONS_SHOWN).min(list.len())];
    let longest = shown
        .iter()
        .map(|s| s.text.chars().count())
        .max()
        .unwrap_or(0);
    let label_width = longest.clamp(SUGGESTION_LABEL, (width / 2).max(SUGGESTION_LABEL));
    let mut lines: Vec<Line<'static>> = list
        .iter()
        .enumerate()
        .skip(start)
        .take(SUGGESTIONS_SHOWN)
        .map(|(i, s)| {
            let on = i == picked;
            let label = pad(&truncate(&s.text, label_width), label_width);
            let room = width.saturating_sub(4 + label_width + 1);
            Line::from(vec![
                Span::styled(if on { "  ❯ " } else { "    " }, Style::new().fg(LAVENDER)),
                Span::styled(
                    label,
                    if on {
                        Style::new().fg(LAVENDER)
                    } else {
                        Style::new()
                    },
                ),
                Span::styled(format!(" {}", truncate(&s.detail, room)), grey()),
            ])
        })
        .collect();
    if more > 0 {
        lines.push(Line::styled(format!("    ↓ {more} more"), grey()));
    }
    lines
}

/// Where the next new session runs, for the right of the hint row: full, or without the project
/// when that does not fit.
fn place_spans(app: &App, with_project: bool) -> Vec<Span<'static>> {
    let target = match app.placement() {
        Some(m) if app.placement_from_mention() => format!("{m} (@mention)"),
        Some(m) => m,
        None => "any machine".to_owned(),
    };
    let mut spans = vec![
        Span::styled("on ", grey()),
        Span::styled(target, Style::new().fg(LAVENDER)),
    ];
    if let Some((repo, sub)) = app.target().filter(|_| with_project) {
        let short = repo.rsplit_once('/').map_or(repo.as_str(), |(_, r)| r);
        let place = match sub {
            Some(s) => format!("{short}/{s}"),
            None => short.to_owned(),
        };
        spans.push(Span::styled(" in ", grey()));
        spans.push(Span::styled(place, Style::new().fg(LAVENDER)));
    }
    spans.push(Span::styled(" · ctrl+o  ", grey()));
    spans
}

/// The hint row, with where a new session runs on its right while the bottom input shows.
fn hint_row(app: &App, now: Instant, width: usize) -> Line<'static> {
    let mut line = footer(app, now);
    if app.peek || app.opening.is_some() {
        return line;
    }
    let used = line.width();
    for with_project in [true, false] {
        let right = place_spans(app, with_project);
        let w: usize = right.iter().map(Span::width).sum();
        if used + 2 + w <= width {
            line.spans.push(Span::raw(" ".repeat(width - used - w)));
            line.spans.extend(right);
            break;
        }
    }
    line
}

/// A machine's shared Claude files in a line, and whether it needs a look.
fn share_text(sh: &crate::fleet::proto::ShareStatus) -> (String, bool) {
    let role = if sh.seed { "seed" } else { "shared" };
    if !sh.online {
        let why = sh.error.as_deref().unwrap_or("share not mounted");
        return (format!("claude files: {why} ({})", sh.dir), true);
    }
    let mut text = format!(
        "claude files {role} via {} · {} folders linked",
        sh.dir, sh.linked
    );
    if !sh.conflicts.is_empty() {
        text.push_str(&format!(
            " · {} conflicts kept in the share",
            sh.conflicts.len()
        ));
    }
    if let Some(p) = sh.problems.first() {
        text.push_str(&format!(" · {p}"));
    }
    (text, !sh.conflicts.is_empty() || !sh.problems.is_empty())
}

/// `1234567890` as `1.1 GB`.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// The machines screen: each machine's health, its sessions, worktrees and recent cleanups.
fn machine_lines(app: &App, width: usize, now_ms: u64) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let name_w = app
        .snap
        .machines
        .iter()
        .map(|m| m.name.chars().count())
        .max()
        .unwrap_or(0);
    for m in &app.snap.machines {
        let (glyph, color) = if m.online {
            ("●", GREEN)
        } else {
            ("○", GREY)
        };
        let sessions: Vec<_> = app
            .snap
            .sessions
            .iter()
            .filter(|s| s.machine == m.name)
            .collect();
        let count = |st: SessionState| sessions.iter().filter(|s| s.info.state == st).count();
        let mut health = Vec::new();
        if m.load.cores > 0 {
            match m.load.load1 {
                Some(l) => health.push(format!("load {l:.1}/{}", m.load.cores)),
                None => health.push(format!("{} cores", m.load.cores)),
            }
        }
        if let Some(f) = m.load.mem_free {
            health.push(format!("mem {:.0}% free", f * 100.0));
        }
        let r = &m.resources;
        let mut disk_low = false;
        if let (Some(free), Some(total)) = (r.disk_free_bytes, r.disk_total_bytes) {
            let pct = free as f64 * 100.0 / total.max(1) as f64;
            disk_low = pct < 10.0;
            health.push(format!("disk {} free ({pct:.0}%)", bytes(free)));
        }
        let mut spans = vec![
            Span::styled(format!("  {glyph} "), Style::new().fg(color)),
            Span::styled(
                pad(&m.name, name_w + 2),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if m.online {
                    health.join(" · ")
                } else {
                    "offline".to_owned()
                },
                if disk_low {
                    Style::new().fg(AMBER)
                } else {
                    grey()
                },
            ),
        ];
        let mut versions = Vec::new();
        if let Some(cc) = &m.cc_version {
            versions.push(format!("Claude Code {cc}"));
        }
        if let Some(pt) = &m.pooltime_version {
            versions.push(format!("pooltime {pt}"));
        }
        if !versions.is_empty() {
            spans.push(Span::styled(
                format!("   {}", versions.join(" · ")),
                Style::new().fg(DARK_GREY),
            ));
        }
        out.push(Line::from(spans));
        let indent = " ".repeat(name_w + 6);
        out.push(Line::styled(
            format!(
                "{indent}{} working · {} waiting · {} done",
                count(SessionState::Working),
                count(SessionState::Blocked),
                count(SessionState::Done)
                    + count(SessionState::Stopped)
                    + count(SessionState::Failed),
            ),
            grey(),
        ));
        if !r.worktrees.is_empty() {
            let total: u64 = r.worktrees.iter().filter_map(|w| w.bytes).sum();
            let removable: Vec<_> = r.worktrees.iter().filter(|w| w.removable).collect();
            let mut text = format!("{indent}{} worktrees ({})", r.worktrees.len(), bytes(total));
            if !removable.is_empty() {
                let reclaim = r
                    .reclaimable_bytes
                    .unwrap_or_else(|| removable.iter().filter_map(|w| w.bytes).sum());
                text.push_str(&format!(
                    " · {} safe to remove ({})",
                    removable.len(),
                    bytes(reclaim)
                ));
            }
            let dirty = r.worktrees.iter().filter(|w| w.dirty || w.unpushed).count();
            if dirty > 0 {
                text.push_str(&format!(" · {dirty} with unsaved work"));
            }
            out.push(Line::styled(text, grey()));
        }
        if let Some(sh) = &r.share {
            let (text, warn) = share_text(sh);
            out.push(Line::styled(
                format!("{indent}{text}"),
                if warn { Style::new().fg(AMBER) } else { grey() },
            ));
        }
        if let Some(c) = r.cleaned.first() {
            let name = c.path.rsplit('/').next().unwrap_or(&c.path).to_owned();
            out.push(Line::styled(
                format!(
                    "{indent}cleaned {name} {} ago ({}, {})",
                    age(now_ms, Some(c.at)),
                    bytes(c.bytes),
                    c.reason
                ),
                Style::new().fg(DARK_GREY),
            ));
        }
        out.push(Line::raw(""));
    }
    if out.is_empty() {
        out.push(Line::styled("  no machines have joined yet", grey()));
    }
    out.into_iter()
        .map(|l| {
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            if text.chars().count() > width {
                Line::styled(truncate(&text, width), grey())
            } else {
                l
            }
        })
        .collect()
}

struct Areas {
    head: Rect,
    list: Rect,
    peek: Rect,
    rule1: Rect,
    input: Rect,
    rule2: Rect,
    foot: Rect,
}

fn layout(area: Rect, app: &App) -> Areas {
    let foot = if app.help { HELP_ROWS } else { 1 };
    let peeking = app.selected_session().filter(|_| app.peek);
    // The peek box takes the input's place, as in Claude Code.
    let (peek, input, rules) = match peeking {
        Some(s) => {
            let inner = area.width.saturating_sub(4);
            let wanted =
                (peek_body(s, inner as usize).len() + reply_lines(app, inner).0.len()) as u16 + 3;
            let room = area.height.saturating_sub(HEAD_HEIGHT + foot + 3);
            (wanted.min(room.max(5)), 0, 0)
        }
        None => {
            let lines = input_lines(app, area.width).0.len().min(INPUT_MAX_LINES) as u16;
            (0, lines, 1)
        }
    };
    let [head, list, peek, rule1, input, rule2, foot] = Layout::vertical([
        Constraint::Length(HEAD_HEIGHT),
        Constraint::Min(1),
        Constraint::Length(peek),
        Constraint::Length(rules),
        Constraint::Length(input),
        Constraint::Length(rules),
        Constraint::Length(foot),
    ])
    .areas(area);
    Areas {
        head,
        list,
        peek,
        rule1,
        input,
        rule2,
        foot,
    }
}

/// Every PR number on screen with its link: single-PR rows of the list and the peek box's PRs.
pub fn links(app: &App, size: Rect) -> Vec<Link> {
    let a = layout(size, app);
    let mut out = Vec::new();
    if app.mode == ViewMode::Machines {
        return out;
    }
    let view = list_view(app, size.width as usize, 0);
    let offset = scroll_offset(view.selected_line, view.lines.len(), a.list.height as usize);
    for (line, col, fg, pr) in view.links {
        let Some(y) = line
            .checked_sub(offset)
            .filter(|y| *y < a.list.height as usize)
        else {
            continue;
        };
        out.push(Link {
            x: a.list.x + col as u16,
            y: a.list.y + y as u16,
            text: format!("#{}", pr.number),
            url: pr.url,
            fg,
        });
    }
    if let Some(s) = app.selected_session().filter(|_| app.peek) {
        let inner = peek_block().inner(a.peek);
        let inner_w = inner.width as usize;
        let body = peek_body(s, inner_w);
        let text_rows = a.peek.height.saturating_sub(4) as usize;
        for (i, line) in body.iter().enumerate().take(text_rows) {
            for pr in &s.info.prs {
                if pr.url.is_empty() {
                    continue;
                }
                if let Some((col, fg)) = find_number(line, pr.number).filter(|(c, _)| *c == 0) {
                    out.push(Link {
                        x: inner.x + col as u16,
                        y: inner.y + i as u16,
                        text: format!("#{}", pr.number),
                        url: pr.url.clone(),
                        fg,
                    });
                }
            }
        }
    }
    out
}

/// What is at column `x`, row `y`: a PR number, a list row, or nothing.
pub fn pointer_at(app: &App, size: Rect, x: u16, y: u16) -> Pointer {
    let on = |l: &Link| y == l.y && x >= l.x && x < l.x + l.text.chars().count() as u16;
    if let Some(l) = links(app, size).into_iter().find(on) {
        return Pointer::Link(l.url);
    }
    if app.mode == ViewMode::Machines {
        return Pointer::Nothing;
    }
    let mut list = layout(size, app).list;
    list.height -= suggestion_rows(app, list.height);
    if y < list.y || y >= list.bottom() {
        return Pointer::Nothing;
    }
    let view = list_view(app, size.width as usize, 0);
    let offset = scroll_offset(view.selected_line, view.lines.len(), list.height as usize);
    match view.ids.get(offset + (y - list.y) as usize) {
        Some(Some(id)) => Pointer::Row(id.clone()),
        _ => Pointer::Nothing,
    }
}

/// Rows the @-suggestions take from the bottom of the list.
fn suggestion_rows(app: &App, list_height: u16) -> u16 {
    if app.peek {
        return 0;
    }
    let n = app.suggestions().len();
    let shown = n.min(SUGGESTIONS_SHOWN);
    ((shown + usize::from(n > shown)) as u16).min(list_height)
}

/// How many list rows fit above the input, for page keys.
pub fn list_height(app: &App, size: Rect) -> usize {
    layout(size, app).list.height as usize
}

pub fn render(frame: &mut Frame, app: &App, now: Instant, now_ms: u64) {
    let area = frame.area();
    let width = area.width as usize;
    let mut a = layout(area, app);

    frame.render_widget(Paragraph::new(header(app)), a.head);

    let mut rename_cursor = None;
    let mut offset = 0;
    let suggestions = if app.peek {
        Vec::new()
    } else {
        app.suggestions()
    };
    if !suggestions.is_empty() {
        let more = suggestions.len() - suggestions.len().min(SUGGESTIONS_SHOWN);
        let rows = suggestion_rows(app, a.list.height);
        let area = Rect::new(a.list.x, a.list.bottom() - rows, a.list.width, rows);
        a.list.height -= rows;
        frame.render_widget(
            Paragraph::new(suggestion_lines(&suggestions, app.sugg_index, more, width)),
            area,
        );
    }
    if app.mode == ViewMode::Machines {
        frame.render_widget(Paragraph::new(machine_lines(app, width, now_ms)), a.list);
    } else {
        let view = list_view(app, width, now_ms);
        offset = scroll_offset(view.selected_line, view.lines.len(), a.list.height as usize);
        rename_cursor = view.rename_cursor;
        frame.render_widget(
            Paragraph::new(view.lines).scroll((offset as u16, 0)),
            a.list,
        );
    }

    if let Some(s) = app.selected_session().filter(|_| app.peek) {
        render_peek(frame, a.peek, s, app);
    } else {
        frame.render_widget(Paragraph::new(rule(area.width)), a.rule1);
        let (lines, (cl, cc)) = input_lines(app, area.width);
        let skip = (cl + 1).saturating_sub(a.input.height as usize);
        frame.render_widget(Paragraph::new(lines).scroll((skip as u16, 0)), a.input);
        let cursor_x = a.input.x + cc as u16;
        let cursor_y = a.input.y + cl.saturating_sub(skip) as u16;
        frame.set_cursor_position((cursor_x.min(a.input.right().saturating_sub(1)), cursor_y));
        frame.render_widget(Paragraph::new(rule(area.width)), a.rule2);
    }
    if let Some((line, col)) = rename_cursor {
        if let Some(y) = line
            .checked_sub(offset)
            .filter(|y| *y < a.list.height as usize)
        {
            frame.set_cursor_position((a.list.x + col as u16, a.list.y + y as u16));
        }
    }
    if app.help {
        frame.render_widget(Paragraph::new(help_lines(app, width)), a.foot);
    } else {
        frame.render_widget(Paragraph::new(hint_row(app, now, width)), a.foot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_prompt_wraps_at_spaces_and_the_cursor_follows() {
        let mut app = App::new(None, "h".into());
        app.input.set("fix the slow login test\nthen ship");
        // 15 wide leaves 12 characters a row after the prompt.
        let (lines, cursor) = input_lines(&app, 15);
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(
            text,
            ["❯ fix the ", "  slow login ", "  test", "  then ship"]
        );
        assert_eq!(cursor, (3, 11));
        app.input.cursor = 13; // the `l` of `login`
        assert_eq!(input_lines(&app, 15).1, (1, 7));
        assert_eq!(wrap_row(&['a'; 5], 2), [(0, 2), (2, 4), (4, 5)]);
    }

    #[test]
    fn code_spans_are_bold_and_text_wraps() {
        let lines = wrap_code("run `cargo test` now then `ship it`", 16);
        let text: Vec<String> = lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert_eq!(text, ["run cargo test", "now then ship it"]);
        let bold: Vec<&str> = lines[0]
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(bold, ["cargo test"]);
        assert_eq!(wrap_code("", 10).len(), 1);
        assert_eq!(wrap_code("abcdefghij", 4).len(), 3);
    }
}
