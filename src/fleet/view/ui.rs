//! Drawing the screen: a copy of Claude Code's agent view with a machine tag added.

use std::time::Instant;

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use ratatui::Frame;
use unicode_width::UnicodeWidthChar;

use super::app::{App, Pointer};
use super::model::{
    age, badge_rgb, done_but_working, glyph, pad, pr_cell, pr_tone, row_age, scroll_offset,
    state_group, state_label, summary, truncate, Entry, Group, Head, MoveTone, PrTone, RowId,
    ViewMode,
};
use super::wrapped::{self, Row};
use crate::fleet::proto::{FleetSession, PrInfo, SessionState};
use crate::util::human_bytes;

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
/// Under this many rows the header goes without the blank row above it.
const HEAD_ROOMY: u16 = 30;

/// The header's rows on a screen `height` tall.
fn head_height(height: u16) -> u16 {
    HEAD_HEIGHT - u16::from(height < HEAD_ROOMY)
}

/// Draw the header in `area`, without its blank first row where that has no room.
fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let skip = HEAD_HEIGHT.saturating_sub(area.height);
    let head = Paragraph::new(header(app, area.width)).scroll((skip.min(1), 0));
    frame.render_widget(head, area);
}
const INPUT_MAX_LINES: usize = 6;
const PLACEHOLDER: &str = "describe a task for a new session";
const ARMED: &str = "ctrl+x again to remove";
const SUGGESTIONS_SHOWN: usize = 12;
/// Narrowest the name column gets; it widens to the longest name shown, up to half the width.
const SUGGESTION_LABEL: usize = 16;

fn grey() -> Style {
    Style::new().fg(GREY)
}

fn glyph_style(info: &crate::fleet::proto::SessionInfo) -> Style {
    Style::new().fg(match state_group(info) {
        Group::NeedsInput => AMBER,
        Group::Idle => DARK_GREY,
        Group::Scheduled => GREEN,
        Group::Offline => DARK_GREY,
        _ => match info.state {
            SessionState::Blocked => AMBER,
            SessionState::Failed => RED,
            SessionState::Done if done_but_working(info) => GREY,
            SessionState::Done => GREEN,
            SessionState::Stopped | SessionState::Working | SessionState::Unknown => GREY,
        },
    })
}

pub(super) fn tone_color(tone: PrTone) -> Color {
    match tone {
        PrTone::Merged => PURPLE,
        PrTone::Attention => AMBER,
        PrTone::Passing => GREEN,
        PrTone::Muted => GREY,
    }
}

fn counts_line(app: &App) -> String {
    let c = super::model::counts_for(&app.snap, &app.profile);
    let mut parts = vec![
        format!("{} awaiting input", c.blocked),
        format!("{} working", c.working),
    ];
    if c.idle > 0 {
        parts.push(format!("{} idle", c.idle));
    }
    parts.push(format!("{} completed", c.completed));
    if c.scheduled > 0 {
        parts.push(format!("{} scheduled", c.scheduled));
    }
    if c.automated > 0 {
        parts.push(format!("{} automated", c.automated));
    }
    parts.join(" · ")
}

/// The logo's width, before each header line's text.
const LOGO_WIDTH: usize = 11;

/// The header, `width` wide: the logo beside the versions, where new sessions go with the
/// pool line after it (shortened, then left out, to fit), and the session counts.
fn header(app: &App, width: u16) -> Vec<Line<'static>> {
    let logo = Style::new().fg(ORANGE);
    let default = app.default_place();
    let nobody = if app.default_offline() {
        " (none online)"
    } else {
        ""
    };
    let placement = match &app.place {
        Some(p) if default.starts_with('@') => format!("{p} (default {default})"),
        Some(p) => p.clone(),
        None => format!("{default}{nobody}"),
    };
    let profile = match app.profile.id() {
        Some(id) => Some(format!(" · {} ▾", app.profile_label(id))),
        None if !app.profiles().is_empty() => Some(" · All profiles".to_owned()),
        None => None,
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
            Span::styled(profile.unwrap_or_default(), Style::new().fg(LAVENDER)),
            Span::styled(version, grey()),
        ]),
        Line::from({
            let new = format!("New sessions: {placement}");
            let room = (width as usize).saturating_sub(LOGO_WIDTH + new.chars().count() + 3);
            let mut spans = vec![Span::styled("▝▜██████▀  ", logo), Span::styled(new, grey())];
            let pool = app
                .pool
                .as_ref()
                .filter(|_| app.pool_shown())
                .map(|p| super::pool::spans(p, room, GREY, AMBER, ROSE))
                .unwrap_or_default();
            if !pool.is_empty() {
                spans.push(Span::raw("   "));
                spans.extend(pool);
            }
            spans
        }),
        Line::from({
            let mut spans = vec![
                Span::styled(" ▝▝   ▝▝   ", logo),
                Span::styled(counts_line(app), grey()),
            ];
            // With the assistant on, a quiet clause: how many need the owner, how many it
            // handled.
            spans.extend(app.assistant_clause());
            spans
        }),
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
    } else if let Some(note) = super::model::offline_note(s, &app.snap, now_ms) {
        (note, Style::new().fg(AMBER))
    } else if let Some(m) = &s.info.moving {
        let (text, tone) = super::model::move_note(m);
        let style = match tone {
            MoveTone::Busy => Style::new().fg(LAVENDER),
            MoveTone::Warning => Style::new().fg(AMBER),
            MoveTone::Error => Style::new().fg(RED),
            MoveTone::Quiet => grey(),
        };
        (text, style)
    } else if let Some((note, amber)) = app.assistant_note(s, now_ms) {
        (
            note,
            if amber {
                Style::new().fg(AMBER)
            } else {
                grey()
            },
        )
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
            glyph_style(&s.info),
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
            format!("  {:>w$}", machine_cell(app, s), w = cols.machine),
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
    if cols.level > 0 {
        let level = app.assistant_row_level(s).map_or("", |l| l.as_str());
        spans.push(Span::styled(
            format!("  {level:>w$}", w = cols.level),
            grey(),
        ));
    }
    Line::from(spans)
}

/// A row's machine cell: with every profile shown and more than one in the fleet, the
/// session's profile beside it (`?` for a session from an agent that reports none). While the
/// session moves, both ends: `laptop → mini-1`.
fn machine_cell(app: &App, s: &FleetSession) -> String {
    let at = super::model::move_route(s).unwrap_or_else(|| s.machine.clone());
    // A session with no project: its folder's size, which goes when it has been done a while.
    let machine = match s.info.folder_bytes {
        Some(b) => format!("{at} · {}", human_bytes(b, false)),
        None => at,
    };
    if app.profile.id().is_some() || app.profiles().len() < 2 {
        return machine;
    }
    let label = match s.info.profile.as_deref() {
        Some(id) => s
            .info
            .profile_label
            .clone()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| app.profile_label(id)),
        None => "?".to_owned(),
    };
    format!("{machine} · {label}")
}

struct Cols {
    name: usize,
    summary: usize,
    machine: usize,
    pr: usize,
    /// The assistant's level, right-aligned past the age; 0 unless some listed session has one.
    level: usize,
}

fn columns(app: &App, entries: &[Entry], width: usize, now_ms: u64) -> Cols {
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
    let machine = widest(&|s| machine_cell(app, s).chars().count()).unwrap_or(0);
    let pr = widest(&|s| pr_cell(&s.info.prs).chars().count()).unwrap_or(0);
    let mut level = widest(&|s| {
        app.assistant_row_level(s)
            .map_or(0, |l| l.as_str().chars().count())
    })
    .unwrap_or(0);
    let fixed = 4
        + name
        + 2
        + if machine > 0 { machine + 2 } else { 0 }
        + if pr > 0 { pr + 2 } else { 0 }
        + 2
        + AGE_WIDTH;
    if level > 0 {
        // The level gives way, for this frame, to what a session needing input asks when that
        // would fit without it.
        let with = width.saturating_sub(fixed + level + 2);
        let without = width.saturating_sub(fixed);
        let cut = sessions
            .iter()
            .filter(|s| super::model::group_of(&s.info) == Group::NeedsInput)
            .map(|s| {
                app.assistant_note(s, now_ms)
                    .map_or_else(|| summary(s), |(t, _)| t)
                    .chars()
                    .count()
            })
            .any(|n| n > with && n <= without);
        if cut {
            level = 0;
        }
    }
    Cols {
        name,
        summary: width.saturating_sub(fixed + if level > 0 { level + 2 } else { 0 }),
        machine,
        pr,
        level,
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
    pub bold: bool,
    /// Drawn underlined (the card's links in session text).
    pub underlined: bool,
}

/// Whether a PR link from an agent may be shown and opened: a plain web link only. Anything else
/// could carry terminal escapes into the OSC 8 sequence, or hand the browser opener a `file://`
/// URL or an option (`-…`).
pub fn safe_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The files `lines` name, as links, the lines being drawn at `x`, `y` in `width` columns and
/// `height` rows; one broken over lines gets a link on each, all to the whole file.
fn file_links(
    lines: &[Line],
    target: &super::links::Target,
    (x, y): (u16, u16),
    (width, height): (u16, u16),
) -> Vec<Link> {
    let rows: Vec<Row> = lines
        .iter()
        .map(|l| {
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            Row::of(&text, width)
        })
        .collect();
    let all = (0, rows.len().saturating_sub(1));
    wrapped::refs(&rows, all, false, target, &|_| None)
        .into_iter()
        .flat_map(|r| r.at.into_iter().map(move |at| (at, r.url.clone())))
        .filter(|((row, ..), _)| *row < usize::from(height))
        .filter_map(|((row, from, to), url)| {
            // Painted over in the look of the span it starts in, and only that far (a `:LINE`
            // drawn otherwise keeps its look; it still opens the line).
            let mut col = 0;
            for s in &lines[row].spans {
                let start = col;
                col += s.width() as u16;
                if col <= from {
                    continue;
                }
                let mut at = start;
                let text: String = s
                    .content
                    .chars()
                    .filter(|c| {
                        let here = at;
                        at += c.width().unwrap_or(0) as u16;
                        (from..to).contains(&here)
                    })
                    .collect();
                return Some(Link {
                    x: x + from,
                    y: y + row as u16,
                    text,
                    url,
                    fg: s.style.fg,
                    bold: s.style.add_modifier.contains(Modifier::BOLD),
                    underlined: false,
                });
            }
            None
        })
        .collect()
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
#[derive(Default)]
struct ListView {
    /// (line, column, colour, number, URL) for each single-PR row with a safe link.
    links: Vec<(usize, usize, Option<Color>, u64, String)>,
    lines: Vec<Line<'static>>,
    ids: Vec<Option<RowId>>,
    selected_line: usize,
    /// The group header under the cursor, for the footer.
    selected_head: Option<Head>,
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
        if !h.inside.is_empty() {
            spans.push(Span::styled(format!(" · {}", h.inside), grey()));
        }
    }
    Line::from(spans)
}

/// Whether the list shows its cursor: not while text is typed into the bottom input.
fn list_has_focus(app: &App) -> bool {
    app.input.is_empty() || app.finding
}

impl ListView {
    fn push(&mut self, line: Line<'static>, id: Option<RowId>) {
        self.lines.push(line);
        self.ids.push(id);
    }
}

fn list_view(app: &App, width: usize, now: Instant, now_ms: u64) -> ListView {
    let entries = app.entries();
    let cols = columns(app, &entries, width, now_ms);
    let mut view = ListView::default();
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
                let id = RowId::Header(h.key.clone());
                let selected = app.selected.as_ref() == Some(&id);
                if selected {
                    view.selected_line = view.lines.len();
                    view.selected_head = Some(h.clone());
                }
                let mut line = header_line(h, selected, selected && focus);
                if !selected && app.hover.as_ref() == Some(&id) {
                    line.style = Style::new().bg(HOVER);
                }
                view.push(line, Some(id));
            }
            Entry::Session(i) => {
                let s = &app.snap.sessions[*i];
                let id = &s.info.session_id;
                let row_id = RowId::session(id);
                let selected = app.selected.as_ref() == Some(&row_id);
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
                if !selected && app.hover.as_ref() == Some(&row_id) {
                    line.style = Style::new().bg(HOVER);
                }
                if let [pr] = s.info.prs.as_slice() {
                    if let Some((col, fg)) =
                        find_number(&line, pr.number).filter(|_| safe_url(&pr.url))
                    {
                        let at = view.lines.len();
                        view.links.push((at, col, fg, pr.number, pr.url.clone()));
                    }
                }
                view.push(line, Some(row_id));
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
fn footer_text(app: &App, now: Instant, width: usize, head: Option<&Head>) -> String {
    if app.mode == ViewMode::Assistant {
        return truncate(&app.assistant_footer(width), width.saturating_sub(2));
    }
    if !app.armed(now).is_empty() {
        return "ctrl+x to confirm".into();
    }
    if app.renaming.is_some() {
        return "enter to save · esc to cancel".into();
    }
    if let Some(pick) = &app.move_pick {
        let name = app
            .snap
            .sessions
            .iter()
            .find(|s| s.info.session_id == pick.session_id)
            .map_or("", |s| s.info.name.as_str());
        return match pick.choices.first() {
            Some(c) if c.to.is_none() => format!("{name}: enter to abort the move · esc to cancel"),
            _ => format!("move {name}: ↑/↓ to choose · enter to move · esc to cancel"),
        };
    }
    if app.place_pick.is_some() {
        return "new sessions: ↑/↓ to choose · enter to set · esc to cancel".into();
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
    if let Some(h) = head {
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
    if app.can_move() && width >= 90 {
        return "enter to open · space to reply · ctrl+x to remove · ctrl+g to move · ? for shortcuts"
            .into();
    }
    "enter to open · space to reply · ctrl+x to remove · ? for shortcuts".into()
}

fn footer(app: &App, now: Instant, width: usize, head: Option<&Head>) -> Line<'static> {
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
    if let Some(line) = app
        .assistant_picker_line()
        .filter(|_| app.mode == ViewMode::Assistant)
    {
        return line;
    }
    if app.mode == ViewMode::Assistant && app.assistant.confirming() {
        return Line::styled(
            format!("  {}", footer_text(app, now, width, head)),
            Style::new().fg(AMBER),
        );
    }
    if let Some(said) = app
        .assistant_said()
        .filter(|_| app.mode == ViewMode::Assistant)
    {
        // What a level or care change did: until the next key.
        return Line::styled(
            format!("  {}", truncate(said, width.saturating_sub(2))),
            grey(),
        );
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
    if let Some(w) = app
        .placement_warning()
        .filter(|_| new_session_footer(app, now))
    {
        return Line::styled(format!("  {w}"), Style::new().fg(AMBER));
    }
    if let Some(line) = app
        .assistant_footer_line(width)
        .filter(|_| app.mode == ViewMode::Assistant)
    {
        return line;
    }
    Line::styled(format!("  {}", footer_text(app, now, width, head)), grey())
}

/// The footer is about the task being typed (what [`footer_text`] says as "enter to create").
fn new_session_footer(app: &App, now: Instant) -> bool {
    app.mode != ViewMode::Assistant
        && app.armed(now).is_empty()
        && app.renaming.is_none()
        && !app.peek
        && app.place_pick.is_none()
        && !app.finding
        && !app.esc_armed(now)
        && !app.cleared
        && !app.input.is_empty()
}

/// Claude Code's shortcut table (rows of 4), our additions folded in where it has room; a fifth
/// row for the move key when the fleet server moves sessions.
fn help_cells(app: &App) -> Vec<&'static str> {
    if app.mode == ViewMode::Assistant {
        return app.assistant_help_cells().to_vec();
    }
    let pin = match app.selected_session() {
        Some(s) if s.info.pinned => "ctrl+t to unpin",
        _ => "ctrl+t to pin",
    };
    let mut cells = vec![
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
        "p to switch profiles",
    ];
    let automated = match app.selected_session() {
        Some(s) if s.info.automated.is_some() => "opt+a to make yours",
        _ => "opt+a to mark automated",
    };
    let extra = [
        (app.can_move(), "ctrl+g to move"),
        (app.can_respawn(), "ctrl+l to respawn"),
        (app.can_automate(), automated),
    ];
    cells.extend(extra.iter().filter(|(on, _)| *on).map(|(_, c)| *c));
    cells.resize(cells.len().next_multiple_of(4), "");
    if app.assistant_on() {
        cells.extend(["ctrl+n for the Assistant", "", "", ""]);
    }
    cells
}

/// The rows the help table takes, when it shows.
fn help_rows(app: &App) -> u16 {
    if app.help {
        (help_cells(app).len() / 4) as u16
    } else {
        0
    }
}

/// The Assistant picker's second footer line (what the highlighted value does), while open.
fn picker_detail(app: &App) -> Option<Line<'static>> {
    app.assistant_picker_detail()
        .filter(|_| app.mode == ViewMode::Assistant && !app.help)
}

/// The footer's rows: the help table, else the hint row and, under the Assistant's picker, its
/// second line.
fn foot_rows(app: &App) -> u16 {
    match help_rows(app) {
        0 if picker_detail(app).is_some() => 2,
        n => n,
    }
}

fn help_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let cells = help_cells(app);
    let rows = cells.len() / 4;
    let widths: Vec<usize> = (0..4)
        .map(|c| {
            (0..rows)
                .map(|r| cells[r * 4 + c].chars().count())
                .max()
                .unwrap_or(0)
                + 4
        })
        .collect();
    (0..rows)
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

/// A PR's line: `#N title  state`. While its title and state are unknown, a dim `…` (with why,
/// when looking them up failed) stands in for them.
fn pr_line(pr: &PrInfo, width: usize) -> Line<'static> {
    let color = Style::new().fg(tone_color(pr_tone(pr)));
    let num = format!("#{}", pr.number);
    let state = pr.state.clone();
    let room = width.saturating_sub(num.chars().count() + state.chars().count() + 2);
    let unknown = pr.title.is_empty() && pr.state.is_empty();
    let (title, title_style) = if unknown {
        let text = match pr.lookup_error.as_str() {
            "" => "…".to_owned(),
            why => format!("… {why}"),
        };
        (truncate(&text, room), Style::new().fg(DARK_GREY))
    } else {
        (truncate(&pr.title, room), Style::new())
    };
    let fill = room.saturating_sub(title.chars().count());
    Line::from(vec![
        Span::styled(num, color),
        Span::raw(" "),
        Span::styled(title, title_style),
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
    if let Some(b) = s.info.folder_bytes {
        lines.push(Line::styled(
            truncate(
                &format!(
                    "no project · {} in {} (deleted a while after it finishes; pin to keep)",
                    human_bytes(b, false),
                    super::model::tilde(&s.info.cwd)
                ),
                width,
            ),
            grey(),
        ));
    }
    if let Some(c) = &s.info.cleaned {
        lines.push(Line::styled(truncate(c, width), grey()));
    }
    if let Some(c) = super::model::claude_line(&s.info) {
        lines.push(Line::styled(truncate(&c, width), grey()));
    }
    lines
}

fn peek_block() -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DARK_GREY))
        .padding(Padding::horizontal(1))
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
    wrapped("❯ ", grey(), &app.reply, width)
}

/// The bottom input's lines (ctrl+j adds lines, long ones wrap at `width`) and where its cursor
/// is: (line, column). `rows`: the terminal's: a short one shows the answers of a reply built from
/// several questions in one run, a tall one an answer to a line, as they are sent.
fn input_lines(app: &App, width: u16) -> (Vec<Line<'static>>, (usize, usize)) {
    let (prefix, input) = if app.finding {
        ("⌕ ", &app.filter_text)
    } else if app.mode == ViewMode::Assistant {
        ("❯ ", &app.assistant.draft)
    } else {
        ("❯ ", &app.input)
    };
    // A reply being written in the Assistant mode: the ❯ says so.
    let lead = if app.mode == ViewMode::Assistant && app.assistant.writing() && !app.finding {
        Style::new().fg(LAVENDER)
    } else {
        grey()
    };
    let asked = app.assistant_asked_about();
    if let Some((text, _)) = asked.filter(|_| app.mode == ViewMode::Assistant) {
        // All of the reply `y` would send, dim where it isn't on the line itself.
        let mut held = super::input::Input::default();
        held.set(text);
        let (mut lines, _) = wrapped(prefix, lead, &held, width);
        if lines.len() > 2 && !text.contains('\n') {
            // A long one is read a sentence at a time.
            held.set(&super::assistant::by_sentence(text));
            (lines, _) = wrapped(prefix, lead, &held, width);
        }
        for l in lines.iter_mut().filter(|_| input.is_empty()) {
            l.style = grey();
        }
        return (lines, (0, 2));
    }
    if input.is_empty() && !app.finding && app.mode == ViewMode::Assistant {
        // The recommended reply, dim, as Claude Code shows its prompt suggestion.
        // Only the reply: the footer has the keys.
        if let Some(ghost) = app.assistant_ghost() {
            let ghost = truncate(&ghost, input_room(width));
            let line = Line::from(vec![
                Span::styled(prefix, lead),
                Span::styled(ghost, grey().add_modifier(Modifier::DIM)),
            ]);
            return (vec![line], (0, 2));
        }
    }
    if input.is_empty() {
        let assistant_hint;
        let hint = if app.finding {
            "name or summary · s:state · n:name"
        } else if app.mode == ViewMode::Assistant {
            assistant_hint = truncate(&app.assistant_placeholder(), input_room(width));
            assistant_hint.as_str()
        } else {
            PLACEHOLDER
        };
        let line = Line::from(vec![
            Span::styled(prefix, lead),
            Span::styled(hint.to_owned(), grey()),
        ]);
        return (vec![line], (0, 2));
    }
    wrapped(prefix, lead, input, width)
}

/// `input` after `prefix`, its lines wrapped at `width`, and where its cursor is: (line, column).
fn wrapped(
    prefix: &'static str,
    lead_style: Style,
    input: &super::input::Input,
    width: u16,
) -> (Vec<Line<'static>>, (usize, usize)) {
    let room = input_room(width);
    let chars: Vec<char> = input.text.chars().collect();
    let rows = input.rows(room);
    // The cursor sits on the last row starting at or before it.
    let cursor = input.cursor.min(chars.len());
    let cur_line = rows.iter().rposition(|(a, _)| *a <= cursor).unwrap_or(0);
    let cur_col = 2 + cursor - rows[cur_line].0;
    let lines = rows
        .iter()
        .enumerate()
        .map(|(n, (a, b))| {
            let lead = if n == 0 {
                Span::styled(prefix, lead_style)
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

/// Characters a row of an input `width` wide holds after its `❯ ` and a cursor column.
pub fn input_room(width: u16) -> usize {
    (width as usize).saturating_sub(3).max(1)
}

/// The peek box's text width in a terminal `width` wide.
pub fn peek_inner(width: u16) -> u16 {
    width.saturating_sub(4)
}

/// Completions above the prompt, as Claude Code lists them: the picked one marked `❯`, the
/// window following it, `↓ N more` when the list goes on.
fn suggestion_lines(
    list: &[super::model::Suggestion],
    picked: usize,
    window: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let window = window.max(1);
    let more = list.len() - list.len().min(window);
    let start = picked.saturating_sub(window - 1);
    let shown = &list[start.min(list.len())..(start + window).min(list.len())];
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
        .take(window)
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

/// Where the next new session runs, for the right of the hint row, widest first: the place, the
/// machine the server would most likely pick there, why, and the project; then each left out in
/// turn.
fn place_tiers(app: &App) -> Vec<Vec<Span<'static>>> {
    let d = app.destination();
    let lavender = Style::new().fg(LAVENDER);
    let place = d
        .place
        .unwrap_or_else(|| super::app::ANY_MACHINE.to_owned());
    let with_likely = match &d.likely {
        Some(m) => format!("{place} → {m}"),
        None => place.clone(),
    };
    let with_note = match &d.note {
        Some(n) => format!("{with_likely} ({n})"),
        None => with_likely.clone(),
    };
    let project = app.target().map(|(repo, sub)| {
        let short = repo.rsplit_once('/').map_or(repo.as_str(), |(_, r)| r);
        match sub {
            _ if repo == super::model::FOLDER => "a new folder (@home)".to_owned(),
            Some(s) => format!("{short}/{s}"),
            None => short.to_owned(),
        }
    });
    let on = |what: &str, project: Option<&String>| {
        let mut spans = vec![
            Span::styled("on ", grey()),
            Span::styled(what.to_owned(), lavender),
        ];
        if let Some(p) = project {
            spans.push(Span::styled(" in ", grey()));
            spans.push(Span::styled(p.clone(), lavender));
        }
        spans.push(Span::styled(" · ctrl+o  ", grey()));
        spans
    };
    vec![
        on(&with_note, project.as_ref()),
        on(&with_note, None),
        on(&with_likely, None),
        on(&place, None),
    ]
}

/// The hint row, with where a new session runs on its right while the bottom input shows.
fn hint_row(app: &App, now: Instant, width: usize, head: Option<&Head>) -> Line<'static> {
    let mut line = footer(app, now, width, head);
    if app.peek
        || app.opening.is_some()
        || app.mode == ViewMode::Assistant
        || app.place_pick.is_some()
    {
        return line;
    }
    let used = line.width();
    for right in place_tiers(app) {
        let w: usize = right.iter().map(Span::width).sum();
        if used + 2 + w <= width {
            line.spans.push(Span::raw(" ".repeat(width - used - w)));
            line.spans.extend(right);
            break;
        }
    }
    line
}

/// A machine's Bitwarden login for `pooltime secrets`, in words, and whether it needs a look.
fn secrets_login_text(l: &crate::fleet::proto::SecretsLoginStatus) -> (String, bool) {
    let has = match l.state.as_str() {
        "fleet" => "the fleet's Bitwarden login",
        "own" if l.pending => "a Bitwarden login typed here (the fleet's replaces it)",
        "own" if l.takes => "a Bitwarden login typed here",
        "own" => "its own Bitwarden login",
        _ => "no Bitwarden login",
    };
    match (&l.problem, &l.note) {
        (Some(p), _) => (format!("deploy keys: {has} · {p}"), true),
        (None, Some(n)) => (format!("deploy keys: {has} · {n}"), false),
        (None, None) => (format!("deploy keys: {has}"), false),
    }
}

/// A machine's shared Claude files in a line, and whether it needs a look.
fn share_text(sh: &crate::fleet::proto::ShareStatus) -> (String, bool) {
    let role = if sh.seed { "seed" } else { "shared" };
    if sh.server {
        if !sh.online {
            let why = sh.error.as_deref().unwrap_or("fleet server unreachable");
            return (format!("claude files: {why}"), true);
        }
        let mut text = format!(
            "claude files {role} via the fleet server · {} files",
            sh.files
        );
        if !sh.conflicts.is_empty() {
            text.push_str(&format!(
                " · {} conflicts kept on the server",
                sh.conflicts.len()
            ));
        }
        if let Some(p) = sh.problems.first() {
            text.push_str(&format!(" · {p}"));
        }
        return (text, !sh.conflicts.is_empty() || !sh.problems.is_empty());
    }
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
        let count = |gs: &[Group]| {
            sessions
                .iter()
                .filter(|s| gs.contains(&state_group(&s.info)))
                .count()
        };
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
        // The kernel says the machine is short of memory, whatever the free share reads.
        let pressed = m.online && m.load.mem_pressure == Some(true);
        if pressed {
            health.push("memory pressure".to_owned());
        }
        let r = &m.resources;
        let mut disk_low = false;
        if let (Some(free), Some(total)) = (r.disk_free_bytes, r.disk_total_bytes) {
            let pct = free as f64 * 100.0 / total.max(1) as f64;
            disk_low = pct < 10.0;
            health.push(format!("disk {} free ({pct:.0}%)", human_bytes(free, true)));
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
                if disk_low || pressed {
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
        // Only an update that needs a look: behind, waiting, failed or blocked.
        if let Some(u) = m.update.as_ref().filter(|u| {
            use crate::fleet::proto::UpdateState as S;
            u.auto_update && matches!(u.state, S::Behind | S::Deferred | S::Failed | S::Blocked)
        }) {
            spans.push(Span::styled(
                format!(" · {}", crate::fleet::server::update::update_words(u)),
                Style::new().fg(AMBER),
            ));
        }
        out.push(Line::from(spans));
        let indent = " ".repeat(name_w + 6);
        out.push(Line::styled(
            {
                let mut line = format!(
                    "{indent}{} working · {} waiting",
                    count(&[Group::Working]),
                    count(&[Group::NeedsInput]),
                );
                let idle = count(&[Group::Idle]);
                if idle > 0 {
                    line.push_str(&format!(" · {idle} idle"));
                }
                line.push_str(&format!(" · {} done", count(&[Group::Completed])));
                let scheduled = count(&[Group::Scheduled]);
                if scheduled > 0 {
                    line.push_str(&format!(" · {scheduled} scheduled"));
                }
                line
            },
            grey(),
        ));
        if !r.worktrees.is_empty() {
            let total: u64 = r.worktrees.iter().filter_map(|w| w.bytes).sum();
            let removable: Vec<_> = r.worktrees.iter().filter(|w| w.removable).collect();
            let mut text = format!(
                "{indent}{} worktrees ({})",
                r.worktrees.len(),
                human_bytes(total, true)
            );
            if !removable.is_empty() {
                let reclaim = r
                    .reclaimable_bytes
                    .unwrap_or_else(|| removable.iter().filter_map(|w| w.bytes).sum());
                text.push_str(&format!(
                    " · {} safe to remove ({})",
                    removable.len(),
                    human_bytes(reclaim, true)
                ));
            }
            let dirty = r.worktrees.iter().filter(|w| w.dirty || w.unpushed).count();
            if dirty > 0 {
                text.push_str(&format!(" · {dirty} with unsaved work"));
            }
            out.push(Line::styled(text, grey()));
        }
        // Shells open on this machine through the fleet server, from whom and for how long.
        for sh in app.snap.ssh_sessions.iter().filter(|s| s.machine == m.name) {
            out.push(Line::styled(
                format!(
                    "{indent}ssh from {} · {}",
                    sh.from,
                    age(now_ms, Some(sh.since_ms))
                ),
                Style::new().fg(AMBER),
            ));
        }
        if let Some(sh) = &r.share {
            let (text, warn) = share_text(sh);
            out.push(Line::styled(
                format!("{indent}{text}"),
                if warn { Style::new().fg(AMBER) } else { grey() },
            ));
        }
        if let Some(l) = &r.secrets_login {
            let (text, warn) = secrets_login_text(l);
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
                    human_bytes(c.bytes, true),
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
    /// The list, without the rows the @-suggestions take from its bottom.
    list: Rect,
    suggestions: Rect,
    peek: Rect,
    rule1: Rect,
    input: Rect,
    rule2: Rect,
    foot: Rect,
}

/// Rows a list of `n` completions takes: those shown and its `↓ N more`.
fn suggestion_rows(n: usize) -> u16 {
    let shown = n.min(SUGGESTIONS_SHOWN);
    (shown + usize::from(n > shown)) as u16
}

/// How many of `n` completions show in at most `room` rows, and the rows they take with their
/// `↓ N more`.
fn fit_suggestions(n: usize, room: u16) -> (usize, u16) {
    let rows = suggestion_rows(n);
    if rows <= room {
        (n.min(SUGGESTIONS_SHOWN), rows)
    } else if room >= 2 {
        (room as usize - 1, room)
    } else {
        (room as usize, room)
    }
}

/// The peek box's tallest height in `area` (see [`layout`]).
fn peek_room(area: Rect, help: u16) -> u16 {
    let foot = help.max(1);
    area.height
        .saturating_sub(head_height(area.height) + foot + 3)
        .max(5)
}

/// How many lines a reply being asked about may take in `area`: all but the header, its rules, the
/// question under it and a row of what it is about.
fn asked_room(area: Rect, help: u16) -> usize {
    let rest = head_height(area.height) + help.max(1) + 3;
    (area.height.saturating_sub(rest) as usize).max(3)
}

/// Of the `lines` of a reply, the `most` that show from line `at` on, with how many are above and
/// below in rows of their own; and how far down `at` goes.
fn asked_window(lines: Vec<Line<'static>>, most: usize, at: usize) -> (Vec<Line<'static>>, usize) {
    let total = lines.len();
    if total <= most {
        return (lines, 0);
    }
    // A row for each count: at the top and the bottom one of the two is free.
    let rows = most.saturating_sub(2).max(1);
    let over = total - rows - 1;
    let at = at.min(over);
    let from = if at == 0 { 0 } else { at + 1 };
    let shown = if at == 0 || at == over {
        rows + 1
    } else {
        rows
    };
    let from = from.min(total - shown);
    let below = total - from - shown;
    let count = |mark: &str, n: usize, more: &str| {
        let s = if n == 1 { "" } else { "s" };
        Line::styled(format!("  {mark} {n} more line{s}{more}"), grey())
    };
    let mut out = Vec::new();
    if from > 0 {
        out.push(count("↑", from, ""));
    }
    out.extend(lines.into_iter().skip(from).take(shown));
    if below > 0 {
        out.push(count("↓", below, " · ↑↓ to read"));
    }
    (out, over)
}

/// `peek` is the peek box's wanted height (when it shows), `input` the bottom input's line count,
/// `suggestions` how many completions there are; `help` the help table's rows (0: hidden).
/// An `input` of no lines takes its rules with it (the Assistant's first screen has none); it shows
/// `most` lines at most.
fn layout(
    area: Rect,
    help: u16,
    peek: Option<u16>,
    input: usize,
    suggestions: usize,
    most: usize,
) -> Areas {
    let foot = help.max(1);
    // The peek box takes the input's place, as in Claude Code.
    let (peek, input, rules) = match peek {
        Some(wanted) => (wanted.min(peek_room(area, help)), 0, 0),
        None => (0, input.min(most) as u16, input.min(1) as u16),
    };
    let [head, list, peek, rule1, input, rule2, foot] = Layout::vertical([
        Constraint::Length(head_height(area.height)),
        Constraint::Min(1),
        Constraint::Length(peek),
        Constraint::Length(rules),
        Constraint::Length(input),
        Constraint::Length(rules),
        Constraint::Length(foot),
    ])
    .areas(area);
    let rows = suggestion_rows(suggestions).min(list.height);
    let [list, suggestions] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(rows)]).areas(list);
    Areas {
        head,
        list,
        suggestions,
        peek,
        rule1,
        input,
        rule2,
        foot,
    }
}

/// The peek box's parts: its text above, the reply line below.
struct Peek {
    body: Vec<Line<'static>>,
    text: Rect,
    reply: (Vec<Line<'static>>, (usize, usize)),
    reply_area: Rect,
    /// The reply's completions, under it.
    suggestions: Vec<super::model::Suggestion>,
    /// How many of them show at once.
    window: usize,
    suggestions_area: Rect,
}

/// The list as drawn: its lines from `offset` on.
struct List {
    lines: Vec<Line<'static>>,
    offset: usize,
    rename_cursor: Option<(usize, usize)>,
    selected_head: Option<Head>,
}

/// The Assistant mode as drawn: its projects or a project's page, with what the open decision's
/// session said beside it on a wide screen; or a card's body (from `offset`, in `body`), with
/// "more" marks above and below when it scrolls.
enum Assist {
    Screen {
        lines: Vec<Line<'static>>,
        side: Option<(Rect, Vec<Line<'static>>)>,
    },
    Card {
        lines: Vec<Line<'static>>,
        body: Rect,
        offset: usize,
        up: bool,
        down: bool,
    },
}

/// Where a card of `total` lines goes in `area` scrolled to `scroll`: all of `area` from the
/// top when it fits; else its body above a row that says there is more, and once it is scrolled
/// under one too. `whole`: the lines of each answer: at the top, one that doesn't fit is not begun.
fn card_window(
    area: Rect,
    total: usize,
    scroll: usize,
    whole: &[(usize, usize)],
) -> (Rect, usize, bool, bool) {
    let height = area.height as usize;
    if total > height && height >= 3 {
        if scroll == 0 {
            let rows = height - 1;
            let cut = whole.iter().find(|(from, end)| *from < rows && *end > rows);
            let rows = cut.map_or(rows, |(from, _)| *from).max(1);
            let body = Rect::new(area.x, area.y, area.width, rows as u16);
            return (body, 0, false, true);
        }
        let body = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
        let rows = body.height as usize;
        let offset = scroll.min(total - rows);
        (body, offset, offset > 0, offset + rows < total)
    } else {
        (area, 0, false, false)
    }
}

/// A card's links where they are on screen: its lines from `offset` on, in `body`.
fn card_links(
    links: Vec<super::assistant::rich::CardLink>,
    body: Rect,
    offset: usize,
) -> impl Iterator<Item = Link> {
    links.into_iter().filter_map(move |l| {
        let y = l
            .line
            .checked_sub(offset)
            .filter(|y| *y < body.height as usize)?;
        Some(Link {
            x: body.x + l.col as u16,
            y: body.y + y as u16,
            text: l.text,
            url: l.url,
            fg: l.fg,
            bold: l.bold,
            underlined: true,
        })
    })
}

/// One frame, worked out once: what goes where, for drawing and for [`Hit`].
struct Model {
    areas: Areas,
    assist: Option<Assist>,
    suggestions: Vec<super::model::Suggestion>,
    /// The one picked.
    picked: usize,
    /// None on the machines screen.
    list: Option<List>,
    peek: Option<Peek>,
    input: (Vec<Line<'static>>, (usize, usize)),
}

/// What the last frame showed where: the links on screen, and the list rows for the mouse and
/// page keys.
#[derive(Clone, Debug, Default)]
pub struct Hit {
    list: Rect,
    offset: usize,
    ids: Vec<Option<RowId>>,
    /// What each line of the Assistant's screen is, and how wide the screen is.
    assistant: (Vec<Option<super::assistant::Sel>>, u16),
    pub links: Vec<Link>,
    /// How many lines of a reply being asked about are past the screen ([`App::asked_over`]).
    pub asked_over: usize,
}

impl Hit {
    /// What is at column `x`, row `y`: a PR number, a list row, or nothing.
    pub fn at(&self, x: u16, y: u16) -> Pointer {
        let on = |l: &&Link| y == l.y && x >= l.x && x < l.x + l.text.chars().count() as u16;
        if let Some(l) = self.links.iter().find(on) {
            return Pointer::Link(l.url.clone());
        }
        if y < self.list.y || y >= self.list.bottom() {
            return Pointer::Nothing;
        }
        let line = (y - self.list.y) as usize;
        if let Some(Some(sel)) = self.assistant.0.get(line).filter(|_| x < self.assistant.1) {
            return Pointer::Assistant(sel.clone());
        }
        match self.ids.get(self.offset + line) {
            Some(Some(id)) => Pointer::Row(id.clone()),
            _ => Pointer::Nothing,
        }
    }

    /// How many list rows show, for page keys.
    pub fn list_rows(&self) -> usize {
        self.list.height as usize
    }
}

fn model(app: &App, area: Rect, now: Instant, now_ms: u64) -> (Model, Hit) {
    let width = area.width as usize;
    let peeking = app.selected_session().filter(|_| app.peek);
    let inner_w = peek_inner(area.width);
    let peek_parts = peeking.map(|s| (peek_body(s, inner_w as usize), reply_lines(app, inner_w)));
    let mut input = input_lines(app, area.width);
    let asked = app
        .assistant_asked_about()
        .filter(|_| app.mode == ViewMode::Assistant && peek_parts.is_none());
    let mut most = INPUT_MAX_LINES;
    let mut asked_over = 0;
    if let Some((_, at)) = asked {
        // The owner reads what `y` sends: it has all the room there is, and scrolls past that.
        most = asked_room(area, foot_rows(app));
        (input.0, asked_over) = asked_window(input.0, most, at);
    }
    // The ctrl+g and ctrl+o pickers list where it goes in the completions' place.
    let place_choices = app.place_choices();
    let choices = match (&app.move_pick, &place_choices) {
        (Some(pick), _) => Some((&pick.choices, pick.index)),
        (None, Some((choices, index))) => Some((choices, *index)),
        (None, None) => None,
    };
    let picked = choices.map_or(app.sugg_index, |(_, index)| index);
    let suggestions = match choices {
        Some((choices, _)) => choices
            .iter()
            .map(|c| super::model::Suggestion {
                text: c.label.clone(),
                detail: c.detail.clone(),
            })
            .collect(),
        None => app.suggestions(),
    };
    // The reply's completions go in the peek box, under the reply line.
    let (reply_suggestions, suggestions) = if peek_parts.is_some() {
        (suggestions, Vec::new())
    } else {
        (Vec::new(), suggestions)
    };
    // They take what the box has left after its borders, a line of text, the gap and the reply.
    let reply_room = peek_parts.as_ref().map_or(0, |(_, reply)| {
        peek_room(area, foot_rows(app)).saturating_sub(reply.0.len() as u16 + 4)
    });
    let (reply_window, reply_rows) = fit_suggestions(reply_suggestions.len(), reply_room);
    let wanted = peek_parts
        .as_ref()
        .map(|(body, reply)| (body.len() + reply.0.len()) as u16 + reply_rows + 3);
    let areas = layout(
        area,
        foot_rows(app),
        wanted,
        if app.mode == ViewMode::Assistant && !app.assistant.has_line() {
            0
        } else {
            input.0.len()
        },
        suggestions.len(),
        most,
    );
    let mut hit = Hit {
        list: areas.list,
        asked_over,
        ..Hit::default()
    };
    let list = (!matches!(app.mode, ViewMode::Machines | ViewMode::Assistant)).then(|| {
        let view = list_view(app, width, now, now_ms);
        let offset = scroll_offset(
            view.selected_line,
            view.lines.len(),
            areas.list.height as usize,
        );
        for (line, col, fg, number, url) in view.links {
            let Some(y) = line
                .checked_sub(offset)
                .filter(|y| *y < areas.list.height as usize)
            else {
                continue;
            };
            hit.links.push(Link {
                x: areas.list.x + col as u16,
                y: areas.list.y + y as u16,
                text: format!("#{number}"),
                url,
                fg,
                bold: false,
                underlined: false,
            });
        }
        hit.offset = offset;
        hit.ids = view.ids;
        List {
            lines: view.lines,
            offset,
            rename_cursor: view.rename_cursor,
            selected_head: view.selected_head,
        }
    });
    let peek = peeking.zip(peek_parts).map(|(s, (body, reply))| {
        let inner = peek_block().inner(areas.peek);
        let [text, _gap, reply_area, suggestions] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(reply.0.len() as u16),
            Constraint::Length(reply_rows),
        ])
        .areas(inner);
        if list.is_some() {
            for (i, line) in body.iter().enumerate().take(text.height as usize) {
                for pr in s.info.prs.iter().filter(|pr| safe_url(&pr.url)) {
                    if let Some((col, fg)) = find_number(line, pr.number).filter(|(c, _)| *c == 0) {
                        hit.links.push(Link {
                            x: text.x + col as u16,
                            y: text.y + i as u16,
                            text: format!("#{}", pr.number),
                            url: pr.url.clone(),
                            fg,
                            bold: false,
                            underlined: false,
                        });
                    }
                }
            }
            // Files it names open from wherever the session is ([`super::links`]).
            if let Some(target) = app.link_target(s) {
                hit.links.extend(file_links(
                    &body,
                    &target,
                    (text.x, text.y),
                    (text.width, text.height),
                ));
            }
        }
        Peek {
            body,
            text,
            reply,
            reply_area,
            suggestions: reply_suggestions,
            window: reply_window,
            suggestions_area: suggestions,
        }
    });
    let assist = (app.mode == ViewMode::Assistant).then(|| {
        if app.assistant.card_open() {
            let rows = (areas.list.height as usize).saturating_sub(1);
            let mut card = app.assistant_card_lines(width, rows, now_ms);
            let (total, scroll) = (card.lines.len(), app.assistant.card_scroll());
            let (body, offset, up, down) = card_window(areas.list, total, scroll, &card.whole);
            let last = offset + body.height as usize;
            if let Some(l) = card.lines.get_mut(last.wrapping_sub(1)).filter(|_| down) {
                // The rule over what is under `more`, with nothing of it in view.
                if l.to_string().starts_with(super::assistant::MORE_RULE) {
                    *l = Line::raw("");
                }
            }
            // Its links, where they are on screen.
            hit.links.extend(card_links(card.links, body, offset));
            Assist::Card {
                lines: card.lines,
                body,
                offset,
                up,
                down,
            }
        } else {
            let drawn = app.assistant_screen(width, areas.list.height as usize, now_ms, now);
            let mut lines = drawn.out.lines;
            for (line, sel) in lines.iter_mut().zip(&drawn.rows) {
                if sel.is_some() && *sel == app.assistant.hover && !app.assistant_at(sel.as_ref()) {
                    line.style = Style::new().bg(HOVER);
                }
            }
            hit.links.extend(card_links(drawn.out.links, areas.list, 0));
            let side = drawn.side.map(|(x, out)| {
                let at = Rect::new(
                    areas.list.x + x,
                    areas.list.y,
                    areas.list.width.saturating_sub(x),
                    areas.list.height,
                );
                hit.links.extend(card_links(out.links, at, 0));
                (at, out.lines)
            });
            hit.assistant = (drawn.rows, side.as_ref().map_or(area.width, |(r, _)| r.x));
            Assist::Screen { lines, side }
        }
    });
    let model = Model {
        areas,
        assist,
        suggestions,
        picked,
        list,
        peek,
        input,
    };
    (model, hit)
}

/// What a frame of `area` would show where, without drawing it (for mouse events after a key
/// changed the screen within one frame).
pub fn hit(app: &App, area: Rect, now: Instant, now_ms: u64) -> Hit {
    model(app, area, now, now_ms).1
}

/// Draw the screen; returns where things went, for links, the mouse and page keys.
pub fn render(frame: &mut Frame, app: &App, now: Instant, now_ms: u64) -> Hit {
    let area = frame.area();
    let width = area.width as usize;
    let (m, hit) = model(app, area, now, now_ms);
    let a = &m.areas;

    draw_header(frame, app, a.head);

    if !m.suggestions.is_empty() {
        frame.render_widget(
            Paragraph::new(suggestion_lines(
                &m.suggestions,
                m.picked,
                SUGGESTIONS_SHOWN,
                width,
            )),
            a.suggestions,
        );
    }
    let mut selected_head = None;
    // The terminal shows one cursor: the last position set wins, so the bottom input only takes
    // it when no name is being renamed on screen.
    let mut renaming_shown = false;
    match m.list {
        None if m.assist.is_some() => match m.assist {
            Some(Assist::Card {
                lines,
                body,
                offset,
                up,
                down,
            }) => {
                frame.render_widget(Paragraph::new(lines).scroll((offset as u16, 0)), body);
                // At the card's right edge, not the terminal's.
                let right = a.list.x + a.list.width.min(super::assistant::CARD_WIDTH as u16);
                let mark = |frame: &mut Frame, text: &str, y: u16| {
                    let w = (text.chars().count() as u16).min(a.list.width);
                    let at = Rect::new(right.saturating_sub(w + 1), y, w, 1);
                    frame.render_widget(
                        Paragraph::new(Line::styled(
                            text.to_owned(),
                            Style::new().fg(GREY).add_modifier(Modifier::DIM),
                        )),
                        at,
                    );
                };
                if up {
                    mark(frame, "↑ more", a.list.y);
                }
                if down {
                    mark(frame, "↓ more", a.list.bottom() - 1);
                }
            }
            Some(Assist::Screen { lines, side }) => {
                frame.render_widget(Paragraph::new(lines), a.list);
                if let Some((at, lines)) = side {
                    let bar =
                        vec![Line::styled("│", Style::new().fg(DARK_GREY)); at.height as usize];
                    let x = at.x.saturating_sub(2);
                    frame.render_widget(Paragraph::new(bar), Rect::new(x, at.y, 1, at.height));
                    frame.render_widget(Paragraph::new(lines), at);
                }
            }
            None => {}
        },
        None => frame.render_widget(Paragraph::new(machine_lines(app, width, now_ms)), a.list),
        Some(list) => {
            frame.render_widget(
                Paragraph::new(list.lines).scroll((list.offset as u16, 0)),
                a.list,
            );
            if let Some((line, col)) = list.rename_cursor {
                if let Some(y) = line
                    .checked_sub(list.offset)
                    .filter(|y| *y < a.list.height as usize)
                {
                    frame.set_cursor_position((a.list.x + col as u16, a.list.y + y as u16));
                    renaming_shown = true;
                }
            }
            selected_head = list.selected_head;
        }
    }

    match m.peek {
        Some(p) => {
            frame.render_widget(peek_block(), a.peek);
            frame.render_widget(Paragraph::new(p.body), p.text);
            let (lines, (line, col)) = p.reply;
            frame.render_widget(Paragraph::new(lines), p.reply_area);
            if !p.suggestions.is_empty() && p.window > 0 {
                frame.render_widget(
                    Paragraph::new(suggestion_lines(
                        &p.suggestions,
                        app.sugg_index,
                        p.window,
                        p.suggestions_area.width as usize,
                    )),
                    p.suggestions_area,
                );
            }
            let x = p.reply_area.x + col as u16;
            frame.set_cursor_position((
                x.min(p.reply_area.right().saturating_sub(1)),
                p.reply_area.y + line as u16,
            ));
        }
        None => {
            frame.render_widget(Paragraph::new(rule(area.width)), a.rule1);
            let (lines, (cl, cc)) = m.input;
            let skip = (cl + 1).saturating_sub(a.input.height as usize);
            frame.render_widget(Paragraph::new(lines).scroll((skip as u16, 0)), a.input);
            if !renaming_shown && a.input.height > 0 {
                let cursor_x = a.input.x + cc as u16;
                let cursor_y = a.input.y + cl.saturating_sub(skip) as u16;
                frame.set_cursor_position((
                    cursor_x.min(a.input.right().saturating_sub(1)),
                    cursor_y,
                ));
            }
            frame.render_widget(Paragraph::new(rule(area.width)), a.rule2);
        }
    }
    if app.help {
        frame.render_widget(Paragraph::new(help_lines(app, width)), a.foot);
    } else {
        let mut lines = vec![hint_row(app, now, width, selected_head.as_ref())];
        lines.extend(picker_detail(app));
        frame.render_widget(Paragraph::new(lines), a.foot);
    }
    hit
}

/// The opening screen's lines: what is known of the session being opened (name, where it
/// runs, its state and last summary, its PRs) and how the opening goes.
pub fn opening_lines(
    s: &FleetSession,
    waiting: &super::relay::Waiting,
    width: usize,
) -> Vec<Line<'static>> {
    use super::relay::Phase;
    let room = width.saturating_sub(4).max(10);
    let tick = (waiting.since.as_millis() / 80) as u64;
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("  {} ", glyph(&s.info, tick)), glyph_style(&s.info)),
        Span::styled(
            truncate(&s.info.name, room),
            Style::new().add_modifier(Modifier::BOLD),
        ),
    ])];
    let mut place = format!("{} · {}", s.machine, super::model::tilde(&s.info.cwd));
    if let Some(b) = s.info.folder_bytes {
        place.push_str(&format!(" · {}", human_bytes(b, false)));
    }
    lines.push(Line::styled(
        format!("    {}", truncate(&place, room)),
        grey(),
    ));
    let mut state = state_label(&s.info).to_owned();
    if let Some(w) = s.info.waiting_for.as_deref().filter(|w| !w.is_empty()) {
        state.push_str(&format!(" · {w}"));
    }
    lines.push(Line::styled(
        format!("    {}", truncate(&state, room)),
        glyph_style(&s.info),
    ));
    let text = summary(s);
    if !text.is_empty() {
        lines.push(Line::raw(""));
        for l in wrap_code(&text, room).into_iter().take(8) {
            let mut spans = vec![Span::raw("    ")];
            spans.extend(l.spans.into_iter().map(|sp| sp.patch_style(grey())));
            lines.push(Line::from(spans));
        }
    }
    for pr in s.info.prs.iter().take(2) {
        let mut l = pr_line(pr, room);
        l.spans.insert(0, Span::raw("    "));
        lines.push(l);
    }
    lines.push(Line::raw(""));
    let what = match waiting.phase {
        Phase::Connecting => format!("Connecting to {}…", s.machine),
        Phase::Attaching => format!("Attaching on {}…", s.machine),
        Phase::Fitting => "Fitting it to this window…".to_owned(),
    };
    let mut status = vec![Span::styled(
        format!("  {} {what}", super::model::spinner(tick)),
        Style::new().fg(LAVENDER),
    )];
    if waiting.since.as_secs() >= 1 {
        status.push(Span::styled(
            format!(" {}s", waiting.since.as_secs()),
            grey(),
        ));
    }
    lines.push(Line::from(status));
    lines.push(Line::styled(
        "    esc to go back",
        Style::new().fg(DARK_GREY),
    ));
    lines
}

/// The opening screen: the view's header, then [`opening_lines`] a third of the way down.
pub fn render_opening(
    frame: &mut Frame,
    app: &App,
    s: &FleetSession,
    waiting: &super::relay::Waiting,
) {
    let area = frame.area();
    let [head, body] = Layout::vertical([
        Constraint::Length(head_height(area.height)),
        Constraint::Min(0),
    ])
    .areas(area);
    draw_header(frame, app, head);
    let lines = opening_lines(s, waiting, area.width as usize);
    let top = body
        .height
        .saturating_sub(lines.len() as u16)
        .saturating_div(3);
    let [_, text] = Layout::vertical([Constraint::Length(top), Constraint::Min(0)]).areas(body);
    frame.render_widget(Paragraph::new(lines), text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machines_bitwarden_login_is_one_line() {
        use crate::fleet::proto::SecretsLoginStatus;
        let st = |state: &str, takes, problem: Option<&str>| SecretsLoginStatus {
            state: state.into(),
            takes,
            problem: problem.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            secrets_login_text(&st("fleet", true, None)),
            ("deploy keys: the fleet's Bitwarden login".into(), false)
        );
        assert_eq!(
            secrets_login_text(&st("own", false, None)).0,
            "deploy keys: its own Bitwarden login"
        );
        let (text, warn) = secrets_login_text(&st("none", true, Some("no bw")));
        assert_eq!(text, "deploy keys: no Bitwarden login · no bw");
        assert!(warn);
        // The server having none is information, not amber.
        let mut none = st("none", true, None);
        none.note = Some("the fleet server has no Bitwarden login".into());
        assert_eq!(
            secrets_login_text(&none),
            (
                "deploy keys: no Bitwarden login · the fleet server has no Bitwarden login".into(),
                false
            )
        );
        // "Replaces it" only while the server's differs and isn't saved yet.
        let mut own = st("own", true, None);
        assert_eq!(
            secrets_login_text(&own).0,
            "deploy keys: a Bitwarden login typed here"
        );
        own.pending = true;
        assert!(secrets_login_text(&own)
            .0
            .contains("the fleet's replaces it"));
    }

    #[test]
    fn a_long_prompt_wraps_at_spaces_and_the_cursor_follows() {
        let mut app = App::new(None);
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
        assert_eq!(
            super::super::input::wrap_row(&['a'; 5], 2),
            [(0, 2), (2, 4), (4, 5)]
        );
    }

    #[test]
    fn the_pool_line_sits_beside_new_sessions_and_never_wraps() {
        use super::super::pool::{Pool, Runway};
        let mut app = App::new(None);
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert!(!text(&header(&app, 120)[2]).contains("pool"));
        app.pool = Some(Pool {
            accounts: 3,
            states: vec![("ok", 3)],
            week: Some(0.3),
            usage: crate::cli::status::PoolUse {
                week_used: Some(2.6),
                on_pace: Some(2.7),
                left_now: Some(2.1),
            },
            runway: Runway::Lasts,
            ..Pool::default()
        });
        let wide = text(&header(&app, 113)[2]);
        assert!(
            wide.ends_with("pool 3 subs: 3 ok · runway ok · wk 2.6 used · 2.1 left"),
            "{wide}"
        );
        let wider = text(&header(&app, 160)[2]);
        assert!(
            wider.ends_with(
                "any machine   pool 3 subs: 3 ok · runway ok · week 2.6 subs used \
                 (on pace 2.7) · 2.1 left now"
            ),
            "{wider}"
        );
        for width in [70, 60, 50, 43] {
            let line = text(&header(&app, width)[2]);
            assert!(line.chars().count() <= width as usize, "{width}: {line}");
        }
        assert!(!text(&header(&app, 43)[2]).contains("pool"));
    }

    #[test]
    fn a_pr_without_title_or_state_shows_a_dim_placeholder_and_why() {
        let text = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        let mut pr = PrInfo {
            number: 34,
            ..PrInfo::default()
        };
        let l = pr_line(&pr, 30);
        assert_eq!(text(&l).trim_end(), "#34 …");
        assert_eq!(l.spans[2].style.fg, Some(DARK_GREY));
        pr.lookup_error = "gh not signed in".into();
        assert_eq!(text(&pr_line(&pr, 30)).trim_end(), "#34 … gh not signed in");
        pr.title = "Fix it".into();
        pr.state = "merged".into();
        let l = pr_line(&pr, 20);
        assert_eq!(text(&l), "#34 Fix it    merged");
        assert_eq!(l.spans[2].style.fg, None);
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
