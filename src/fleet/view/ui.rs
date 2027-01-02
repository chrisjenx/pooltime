//! Drawing the screen: a copy of Claude Code's agent view with a machine tag added.

use std::time::Instant;

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::{App, Pointer};
use super::model::{
    age, badge_rgb, done_but_working, glyph, pad, pr_cell, pr_tone, row_age, scroll_offset,
    state_group, state_label, summary, truncate, Entry, Group, Head, MoveTone, PrTone, RowId,
    ViewMode,
};
use super::news;
use super::wrapped::{self, Row};
use crate::fleet::proto::{FlagSource, FleetSession, PrInfo, SessionState};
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
fn head_height(app: &App, height: u16) -> u16 {
    HEAD_HEIGHT + u16::from(reopen_line(app).is_some()) - u16::from(height < HEAD_ROOMY)
}

/// The header's last line, when a newer pooltime is installed that can't take this view's place.
fn reopen_line(app: &App) -> Option<Line<'static>> {
    let Some(super::upgrade::Newer::Reopen { version }) = &app.newer else {
        return None;
    };
    let said = format!("pooltime v{version} is installed: reopen the view");
    Some(Line::styled(format!("{:LOGO_WIDTH$}{said}", ""), grey()))
}

/// Draw the header in `area`, without its blank first row where that has no room.
fn draw_header(frame: &mut Frame, app: &App, area: Rect) {
    let head = header(app, area.width);
    let skip = (head.len() as u16).saturating_sub(area.height);
    let head = Paragraph::new(head).scroll((skip.min(1), 0));
    frame.render_widget(head, area);
}
const INPUT_MAX_LINES: usize = 6;
/// The rows a box beside the list leaves it.
const BESIDE_LIST: u16 = 5;
pub(super) const PLACEHOLDER: &str = "describe a task for a new session";
const ARMED: &str = "ctrl+x again to remove";
const DISMISS: &str = "opt+d to dismiss";
const TAKE_BACK: &str = "opt+d to take it back";
/// What a flag dismissed a moment ago says, on its row or in the status line.
pub(super) const DISMISSED: &str = "dismissed · opt+d to take it back";
const SUGGESTIONS_SHOWN: usize = 12;
/// Narrowest the name column gets; it widens to the longest name shown, up to half the width.
const SUGGESTION_LABEL: usize = 16;

pub(super) fn grey() -> Style {
    Style::new().fg(GREY)
}

fn glyph_style(info: &crate::fleet::proto::SessionInfo) -> Style {
    Style::new().fg(match state_group(info) {
        Group::NeedsInput => AMBER,
        Group::Idle => DARK_GREY,
        Group::Scheduled => GREEN,
        Group::Offline => DARK_GREY,
        _ => match info.state {
            SessionState::Failed => RED,
            SessionState::Done if done_but_working(info) => GREY,
            SessionState::Done => GREEN,
            // Blocked only by a guess here: it works.
            _ => GREY,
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

/// The session counts in `width` columns: those at the end that have no room are left out.
fn counts_line(app: &App, width: usize) -> Vec<Span<'static>> {
    let c = super::model::counts_for(&app.snap, &app.profile, |s| app.assistant_waits(s));
    let mut parts = vec![format!("{} awaiting input", c.blocked)];
    if c.news > 0 {
        parts.push(format!("{} news", c.news));
    }
    parts.push(format!("{} working", c.working));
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
    let bright = Style::new().add_modifier(Modifier::BOLD);
    let (mut spans, mut used) = (Vec::new(), 0);
    for (i, part) in parts.into_iter().enumerate() {
        used += part.width() + if i > 0 { 3 } else { 0 };
        if i > 0 {
            if used > width {
                break;
            }
            spans.push(Span::styled(" · ", grey()));
        }
        let style = if i == 1 && c.news > 0 { bright } else { grey() };
        spans.push(Span::styled(part, style));
    }
    spans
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
    let profile = profile.unwrap_or_default();
    let mut version = format!(" · pooltime v{}", env!("CARGO_PKG_VERSION"));
    if let Some(cc) = app.cc_version() {
        let cc = cc.strip_suffix(" (Claude Code)").unwrap_or(cc);
        let cc = format!(" · Claude Code v{cc}");
        // Left out before it is cut.
        let used = LOGO_WIDTH + "Claude Code fleet".len() + profile.width();
        if used + version.width() + cc.width() <= width as usize {
            version.push_str(&cc);
        }
    }
    let mut lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(" ▐▛███▛█   ", logo),
            Span::styled(
                "Claude Code fleet",
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(profile, Style::new().fg(LAVENDER)),
            Span::styled(version, grey()),
        ]),
        Line::from({
            let new = format!("New sessions: {placement}");
            let room = (width as usize).saturating_sub(LOGO_WIDTH + new.width() + 3);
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
            let mut spans = vec![Span::styled(" ▝▝   ▝▝   ", logo)];
            spans.extend(counts_line(
                app,
                (width as usize).saturating_sub(LOGO_WIDTH),
            ));
            spans
        }),
    ];
    lines.extend(reopen_line(app));
    lines.push(Line::raw(""));
    lines
}

/// `news`: it told its owner something they have not seen.
fn name_style(s: &FleetSession, selected: bool, news: bool) -> Style {
    let style = match s.info.color.as_deref().and_then(badge_rgb) {
        Some((r, g, b)) => Style::new().fg(Color::Rgb(0, 0, 0)).bg(Color::Rgb(r, g, b)),
        None if selected => Style::new().fg(LAVENDER),
        None if news => Style::new(),
        None => grey(),
    };
    match news {
        true => style.add_modifier(Modifier::BOLD),
        false => style,
    }
}

fn pr_span(prs: &[PrInfo], width: usize) -> Vec<Span<'static>> {
    let text = pr_cell(prs);
    let color = match prs {
        [one] => tone_color(pr_tone(one)),
        _ => GREY,
    };
    let fill = width.saturating_sub(text.width());
    vec![
        Span::raw(" ".repeat(fill + 2)),
        Span::styled(text, Style::new().fg(color)),
    ]
}

/// What a row says of its session's flag, in `width` columns: under Needs input as the
/// questions there, elsewhere led by what it is, in amber.
fn flag_text(app: &App, s: &FleetSession, width: usize) -> Option<(String, Style)> {
    use super::model::{fit_what, needs_input, plain, row_group, still_working, STILL_WORKING};
    use crate::fleet::list::Running;
    let flag = s.info.needs_you.as_ref()?;
    if app.dismissed(s).is_some() {
        return Some((DISMISSED.to_owned(), grey()));
    }
    // Above an assistant stands only what it is.
    let assists = app.list_of(s).is_some_and(|h| h.running != Running::Off);
    let said = app.mode == ViewMode::State && !assists && row_group(s) == Group::NeedsInput;
    let (lead, style) = if said {
        ("", grey())
    } else {
        (super::model::NEEDS_YOU, Style::new().fg(AMBER))
    };
    let mut what = plain(&flag.what);
    if needs_input(&s.info) {
        let asks = summary(s);
        if !asks.is_empty() {
            what = format!("{what} · {asks}");
        }
    }
    let (mut text, tail) = fit_what(lead, &what, still_working(&s.info), width);
    if tail {
        text.push_str(STILL_WORKING);
    }
    Some((text, style))
}

struct RowState<'a> {
    selected: bool,
    cursor: bool,
    armed: bool,
    /// The part of the name being typed that shows.
    renaming: Option<&'a str>,
}

/// `text` in `width` columns, cut or followed by spaces.
fn cell(text: &str, width: usize) -> String {
    let text = news::cut(text, width);
    let fill = width.saturating_sub(text.width());
    format!("{text}{}", " ".repeat(fill))
}

/// A session's row as drawn.
struct Drawn {
    line: Line<'static>,
    /// Under it, while there is news the owner has not seen.
    second: Option<Line<'static>>,
    /// That news is all there (`None`: there is none).
    whole: Option<bool>,
}

fn row(s: &FleetSession, st: &RowState, cols: &Cols, app: &App, now_ms: u64) -> Drawn {
    let told = news::of(&s.info);
    let unseen = told.as_ref().is_some_and(|(_, _, seen)| !seen);
    let name = match st.renaming {
        Some(text) => text.to_owned(),
        None => truncate(&shown(row_name(app, s)), cols.name),
    };
    let name_style = if st.renaming.is_some() {
        Style::new().fg(LAVENDER)
    } else {
        name_style(s, st.selected, unseen)
    };
    let asks = cols.narrow && super::allow::at_a_prompt(&s.info);
    let (machine, summary_w) = match asks && cols.machine > 0 {
        true => (0, cols.summary + cols.machine + 2),
        false => (cols.machine, cols.summary),
    };
    let its = assistant_says(app, s, summary_w).filter(|_| !st.armed);
    // What the text starts with that the cut leaves whole.
    let mut note = String::new();
    // What the row says of its own, which keeps its first line; without that the news is its text.
    let mut own = true;
    let (text, text_style) = if st.armed {
        (ARMED.to_owned(), Style::new().fg(ROSE))
    } else if its.is_some() {
        (String::new(), grey())
    } else if let Some(note) = super::model::offline_note(s, &app.snap, app.local_machine(), now_ms)
    {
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
    } else if let Some(flag) = flag_text(app, s, summary_w) {
        flag
    } else {
        let lead = match app.mode {
            ViewMode::Folder => state_label(&s.info),
            _ => "",
        };
        let board = super::model::board_note(&s.info);
        own = board.is_some() || super::model::asks(&s.info);
        if let Some(n) = board {
            note = match lead {
                "" => n,
                lead => format!("{lead} · {n}"),
            };
        }
        let summary = super::model::row_summary(s, app.mode);
        let said = [lead, &summary].into_iter().filter(|t| !t.is_empty());
        (said.collect::<Vec<_>>().join(" · "), grey())
    };
    let room = summary_w;
    let as_today = || {
        if let Some(its) = &its {
            return its.spans(room);
        }
        let text = super::model::truncate_after(&note, &text, room);
        vec![Span::styled(pad(&text, room), text_style)]
    };
    let mut below = String::new();
    let mut whole = None;
    let said = match told {
        None => as_today(),
        Some((_, _, true)) if own => as_today(),
        Some((news, ..)) if own => {
            whole = Some(news.width() <= room);
            below = news::cut(&news, room);
            as_today()
        }
        Some((news, _, seen)) => {
            let lead = super::model::news_lead(s, app.mode);
            if seen {
                vec![Span::styled(cell(&format!("{lead}{news}"), room), grey())]
            } else {
                let (first, second, all) = news::two_lines(&news, lead.width(), room);
                whole = Some(all);
                below = second;
                let lead = match first.is_empty() {
                    true => news::cut(lead.trim_end_matches(" · "), room),
                    false => lead,
                };
                let left = room.saturating_sub(lead.width());
                vec![Span::styled(lead, grey()), Span::raw(cell(&first, left))]
            }
        }
    };
    let second =
        (!below.is_empty()).then(|| Line::raw(format!("{}{below}", " ".repeat(4 + cols.name + 2))));
    let (sign, sign_style) = match its.as_ref().and_then(|i| i.sign) {
        Some(sign) => sign,
        None => (glyph(&s.info, app.tick), glyph_style(&s.info)),
    };
    let mut spans = vec![
        Span::styled(
            if st.cursor { "❯ " } else { "  " },
            Style::new().fg(LAVENDER),
        ),
        Span::styled(format!("{sign} "), sign_style),
        Span::styled(name.clone(), name_style),
        Span::raw(" ".repeat(cols.name.saturating_sub(name.width()) + 2)),
    ];
    spans.extend(said);
    if machine > 0 {
        spans.push(Span::styled(
            left_padded(&machine_cell(app, s), machine),
            Style::new().fg(DARK_GREY),
        ));
    }
    if cols.pr > 0 {
        spans.extend(pr_span(&s.info.prs, cols.pr));
    }
    let asked = its.as_ref().and_then(|i| i.since);
    let since = asked.or_else(|| row_age(&s.info));
    spans.push(Span::styled(
        format!("  {:>w$}", age(now_ms, since), w = AGE_WIDTH),
        grey(),
    ));
    Drawn {
        line: Line::from(spans),
        second,
        whole,
    }
}

/// `text` on the right of a cell of `width` columns, two after the one before.
fn left_padded(text: &str, width: usize) -> String {
    let fill = width.saturating_sub(text.width());
    format!("  {}{text}", " ".repeat(fill))
}

/// A name without the characters that a terminal doesn't draw, which would shift the cells after it.
fn shown(name: &str) -> std::borrow::Cow<'_, str> {
    match name.contains(char::is_control) {
        true => super::model::plain(name).into(),
        false => name.into(),
    }
}

/// What a row calls `s`: an assistant by what it is for, unless its owner named it otherwise.
pub(super) fn row_name<'a>(app: &'a App, s: &'a FleetSession) -> &'a str {
    match app.list_of(s) {
        Some(h)
            if h.running != crate::fleet::list::Running::Off
                && s.info.name == format!("Assistant for {}", h.title) =>
        {
            &h.title
        }
        _ => &s.info.name,
    }
}

/// What the row of an assistant says of it, in place of what its session does.
#[derive(Default)]
struct Its {
    /// What stands before its name.
    sign: Option<(char, Style)>,
    /// What matters most, and the rest in grey.
    lead: String,
    style: Style,
    rest: String,
    /// Since when what it says waits.
    since: Option<u64>,
}

impl Its {
    fn rest(text: impl Into<String>) -> Its {
        Its {
            rest: text.into(),
            ..Its::default()
        }
    }

    fn lead(lead: impl Into<String>, style: Style, rest: impl Into<String>) -> Its {
        Its {
            lead: lead.into(),
            style,
            rest: rest.into(),
            ..Its::default()
        }
    }

    fn since(self, since: Option<u64>) -> Its {
        Its { since, ..self }
    }

    fn sign(self, sign: char, style: Style) -> Its {
        Its {
            sign: Some((sign, style)),
            ..self
        }
    }

    fn spans(&self, room: usize) -> Vec<Span<'static>> {
        let lead = news::cut(&self.lead, room);
        let rest = cell(&self.rest, room - lead.width());
        vec![Span::styled(lead, self.style), Span::styled(rest, grey())]
    }
}

/// What of its list waits for its owner, after `lead`: how much, and the first. In less than `room`
/// columns what a change is for goes, so that more is left of the first.
fn waits_for(lead: &str, w: &super::page::Waits, room: usize) -> String {
    let of = |n: u64, one: &str, more: &str| match n {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {more}")),
    };
    let text = |change: &str, changes: &str| {
        let all = [
            of(w.questions + w.steps, "question", "questions"),
            of(w.announced, "that can't be undone", "that can't be undone"),
            of(w.changes, change, changes),
            of(w.close, "to close", "to close"),
            Some(w.first.clone()).filter(|f| !f.is_empty()),
        ];
        let all: Vec<String> = all.into_iter().flatten().collect();
        format!("{lead}{}", all.join(" · "))
    };
    let whole = text("change to approve", "changes to approve");
    match whole.width() > room && w.questions > 0 {
        true => text("change", "changes"),
        false => whole,
    }
}

/// How it is with the assistant `s`, in `room` columns; `None`: as its session says itself.
fn assistant_says(app: &App, s: &FleetSession, room: usize) -> Option<Its> {
    use crate::fleet::list::Running;
    let h = app.list_of(s)?;
    let amber = Style::new().fg(AMBER);
    let away = s.offline_since.is_some();
    match h.running {
        Running::SettingUp if away => None,
        Running::SettingUp => set_up_says(h, room),
        Running::Off if away => None,
        Running::Off => Some(Its::rest("turned off")),
        Running::Paused => {
            let its = match &h.asks {
                _ if away => {
                    let local = app.local_machine();
                    let why = super::model::offline_words(&s.machine, &app.snap, local);
                    Its::rest(format!("paused · {why}"))
                }
                asks if asks.any() => {
                    Its::rest(waits_for("paused · ", asks, room)).since(asks.since)
                }
                _ => Its::rest(app.sessions_say(h).unwrap_or_default()),
            };
            Some(its.sign('‖', grey()))
        }
        Running::On if away => {
            let why = super::model::offline_words(&s.machine, &app.snap, app.local_machine());
            let its = match h.asks.any() {
                true => Its::lead(waits_for(&format!("{why}. "), &h.asks, room), amber, "")
                    .since(h.asks.since),
                false => Its::lead(format!("{why}."), amber, " Waits for it"),
            };
            Some(its.sign('!', amber))
        }
        Running::On if s.info.moving.is_some() => None,
        Running::On if app.dismissed(s).is_some() => None,
        // What they can do comes first, also where its session is over.
        Running::On if h.asks.any() => {
            let mut asks = h.asks.clone();
            // Nothing else says what its own flag is about.
            if let Some(flag) = &s.info.needs_you {
                let what = super::model::plain(&flag.what);
                asks.first = format!("{}{what}", super::model::NEEDS_YOU);
                asks.since = Some(asks.since.map_or(flag.since, |t| t.min(flag.since)));
            }
            // It works on none of the answers.
            let over = match s.info.state {
                SessionState::Failed => "failed · ",
                SessionState::Stopped => "stopped · ",
                _ => "",
            };
            let its = Its::lead(waits_for(over, &asks, room), amber, "").since(asks.since);
            Some(its.sign('✻', amber))
        }
        Running::On if super::model::needs_owner(&s.info) => None,
        // It answers to nothing any more, whatever its sessions do.
        Running::On if matches!(s.info.state, SessionState::Failed | SessionState::Stopped) => None,
        Running::On => match app.pool.as_ref().map(|p| &p.runway) {
            Some(super::pool::Runway::Out { until }) => {
                let until = until.as_ref().map(|u| format!(" until {u}"));
                let until = until.unwrap_or_default();
                let text = format!("waits: your Claude plan is used up{until}");
                Some(Its::rest(text).sign('✻', grey()))
            }
            // Nothing stands still for what only wants their yes: that is said, and isn't amber.
            _ => {
                let close = Some(h.asks.close).filter(|n| *n > 0);
                let close = close.map(|n| format!("{n} to close"));
                let all: Vec<String> = close.into_iter().chain(app.sessions_say(h)).collect();
                (!all.is_empty()).then(|| Its::rest(all.join(" · ")))
            }
        },
    }
}

/// How far one is that isn't approved yet.
fn set_up_says(h: &super::page::Head, room: usize) -> Option<Its> {
    let short = h.setup.as_ref()?;
    let amber = Style::new().fg(AMBER);
    Some(match (short.is.as_str(), &short.why) {
        ("reading", None) => Its::rest("reading, then one page to approve"),
        ("reading", Some(why)) => Its::lead(format!("waits: {why}"), amber, ""),
        ("ready", _) => Its::lead("ready: one page for you to approve", amber, "").sign('✻', amber),
        ("failed", why) => {
            let red = Style::new().fg(RED);
            let why = why.as_deref().unwrap_or("it ended too early");
            let (lead, again) = ("stopped reading:", " · enter to try again");
            let mut rest = format!(" {why}{again}");
            if lead.width() + rest.width() > room {
                rest = format!(" {why}");
            }
            Its::lead(lead, red, rest).sign('•', red)
        }
        _ => return None,
    })
}

/// The row of the assistant `s`, alone.
pub(super) fn assistant_row(
    app: &App,
    s: &FleetSession,
    width: usize,
    now_ms: u64,
) -> Line<'static> {
    let its = |x: &FleetSession| x.info.session_id == s.info.session_id;
    let at = app.snap.sessions.iter().position(its).unwrap_or_default();
    let cols = columns(app, &[Entry::Session(at)], width);
    let st = RowState {
        selected: true,
        cursor: false,
        armed: false,
        renaming: None,
    };
    row(s, &st, &cols, app, now_ms).line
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
    /// There is little room: a session at a permission prompt shows more of what it asks, not where.
    narrow: bool,
}

/// Under this many columns.
const NARROW: usize = 80;

fn columns(app: &App, entries: &[Entry], width: usize) -> Cols {
    let sessions: Vec<&FleetSession> = entries
        .iter()
        .filter_map(|e| match e {
            Entry::Session(i) => Some(&app.snap.sessions[*i]),
            _ => None,
        })
        .collect();
    let widest = |cell: &dyn Fn(&FleetSession) -> usize| sessions.iter().map(|s| cell(s)).max();
    let name = widest(&|s| shown(row_name(app, s)).width())
        .unwrap_or(0)
        .min(NAME_MAX)
        .min(width / 2);
    let machine = widest(&|s| machine_cell(app, s).width()).unwrap_or(0);
    let pr = widest(&|s| pr_cell(&s.info.prs).width()).unwrap_or(0);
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
        narrow: width < NARROW,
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
}

/// So many columns `text` has on the screen: letter by letter, as it is drawn, and what can't be
/// drawn left out.
pub(super) fn cols(text: &str) -> usize {
    (Span::raw(text).styled_graphemes(Style::new()))
        .filter(|g| !g.symbol.contains(char::is_control))
        .map(|g| g.symbol.width())
        .sum()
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
    /// The selected row's first line and its last.
    selected_line: usize,
    selected_last: usize,
    /// Unseen news: the first line of its row, the last, and whether it is whole on those.
    news: Vec<(usize, usize, news::Up)>,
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
        if h.count > 0 {
            spans.push(Span::styled(format!(" {}", h.count), bold.fg(GREY)));
        }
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
    let cols = columns(app, &entries, width);
    let mut view = ListView::default();
    let armed = app.armed(now);
    let focus = list_has_focus(app);
    let problem = app.snap.update_problem.as_ref();
    if let Some(p) = problem {
        let text = super::model::update_banner(p, app.local_machine(), width.saturating_sub(2));
        view.push(
            Line::styled(format!("  {text}"), Style::new().fg(AMBER)),
            None,
        );
    }
    // The line above says that it is offline.
    let said = |name: &str| problem.is_some_and(|p| p.offline && p.machine == name);
    let offline = |m: &&crate::fleet::proto::MachineInfo| !m.online && !said(&m.name);
    for m in app.snap.machines.iter().filter(offline) {
        let (text, look) = super::model::offline_banner(&m.name, app.local_machine());
        let style = if look { Style::new().fg(AMBER) } else { grey() };
        view.push(Line::styled(format!("  {text}"), style), None);
    }
    for m in &app.snap.machines {
        if let Some(text) = super::machines::restart_banner(app, m, width.saturating_sub(2)) {
            view.push(
                Line::styled(format!("  {text}"), Style::new().fg(AMBER)),
                None,
            );
        }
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
                    view.selected_last = view.lines.len();
                    view.selected_head = Some(h.clone());
                }
                let mut line = header_line(h, selected, selected && focus);
                if !selected && app.hover.as_ref() == Some(&id) {
                    line.style = Style::new().bg(HOVER);
                }
                view.push(line, Some(id));
            }
            Entry::SetUp => {
                let id = RowId::SetUp;
                let selected = app.selected.as_ref() == Some(&id);
                if selected {
                    view.selected_line = view.lines.len();
                    view.selected_last = view.lines.len();
                }
                let mut line = super::start::row(app, width, selected, selected && focus, now);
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
                    .map(|(_, name)| name.in_line(cols.name));
                if let Some((_, col)) = &renaming {
                    view.rename_cursor = Some((view.lines.len(), 4 + col));
                }
                let st = RowState {
                    selected,
                    cursor: selected && focus,
                    armed: armed.contains(id),
                    renaming: renaming.as_ref().map(|(text, _)| text.as_str()),
                };
                let Drawn {
                    mut line,
                    mut second,
                    whole,
                } = row(s, &st, &cols, app, now_ms);
                if !selected && app.hover.as_ref() == Some(&row_id) {
                    for l in std::iter::once(&mut line).chain(&mut second) {
                        l.style = Style::new().bg(HOVER);
                    }
                }
                if let [pr] = s.info.prs.as_slice() {
                    if let Some((col, fg)) =
                        find_number(&line, pr.number).filter(|_| safe_url(&pr.url))
                    {
                        let at = view.lines.len();
                        view.links.push((at, col, fg, pr.number, pr.url.clone()));
                    }
                }
                let first = view.lines.len();
                view.push(line, Some(row_id.clone()));
                if let Some(l) = second {
                    view.push(l, Some(row_id));
                }
                let last = view.lines.len() - 1;
                if selected {
                    view.selected_last = last;
                }
                if let (Some(whole), Some(n)) = (whole, &s.info.news) {
                    let (id, at) = (id.clone(), n.at);
                    view.news.push((first, last, news::Up { id, at, whole }));
                }
            }
        }
    }
    if !entries.iter().any(|e| {
        matches!(
            e,
            Entry::Session(_)
                | Entry::Header(Head {
                    collapsed: true,
                    ..
                })
        )
    }) {
        if !entries.is_empty() {
            view.push(Line::raw(""), None);
        }
        let text = if !app.connected {
            "  connecting to the fleet server…"
        } else if app.filter().is_empty() {
            if !app.snap.machines.iter().any(|m| m.online) {
                NO_MACHINE
            } else if app.placeable().is_empty() {
                "  no sessions yet: no machine that is online takes new ones"
            } else {
                "  no sessions yet: describe a task below to start one"
            }
        } else {
            "  nothing matches"
        };
        view.push(Line::styled(text, grey()), None);
    }
    view
}

/// The empty list where no task could start either.
const NO_MACHINE: &str = "  no sessions yet: a task can start once a machine is online";

fn rule(width: u16) -> Line<'static> {
    Line::styled("─".repeat(width as usize), Style::new().fg(DARK_GREY))
}

/// The hint line under the input, as Claude Code words it for each state.
fn footer_text(app: &App, now: Instant, width: usize, head: Option<&Head>) -> String {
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
    // What opt+d does here, where it does something.
    let flag = app
        .selected_session()
        .filter(|s| s.info.needs_you.is_some());
    let flag = flag.map(|s| match app.dismissed(s) {
        Some(_) => TAKE_BACK,
        None => DISMISS,
    });
    if let Some(ask) = app.ask.as_ref().filter(|_| app.ask_in()) {
        return ask.footer(app.ask_has_next(), width.saturating_sub(2), now);
    }
    if app.peek {
        let keys = if app.reply.is_empty() {
            "enter to open · space to close"
        } else {
            match app.selected_session() {
                Some(s) if super::allow::at_a_plan(&s.info) => {
                    match crate::fleet::plan::approves(&app.reply.text) {
                        true => "enter to approve the plan · esc to close",
                        false => "enter to send the plan back with this · esc to close",
                    }
                }
                _ => "enter to send · esc to close",
            }
        };
        let flag = flag.map(|f| format!(" · {f}")).unwrap_or_default();
        return format!("{keys}{flag} · ctrl+x to remove");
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
        let scroll = if app.machines_overflow > 0 {
            "↑/↓ to scroll · "
        } else {
            ""
        };
        return format!("{scroll}ctrl+s to switch views · esc to go back · ? for shortcuts");
    }
    if app.selected == Some(RowId::SetUp) {
        return "enter to open · ctrl+x to hide · ? for shortcuts".into();
    }
    let unapproved = |s: &&FleetSession| {
        let is = |h: &super::page::Head| {
            h.setup.is_some() && h.running == crate::fleet::list::Running::SettingUp
        };
        app.list_of(s).is_some_and(is)
    };
    if let Some(s) = app.selected_session().filter(unapproved) {
        if app.ask.is_none() {
            let short = app.list_of(s).and_then(|h| h.setup.as_ref());
            let does = match short.is_some_and(|s| s.is == "failed") {
                true => "try again",
                false => "open",
            };
            return format!("enter to {does} · ctrl+x to stop it · ? for shortcuts");
        }
    }
    let its = app.selected_session().and_then(|s| app.list_of(s));
    if let Some(h) = its.filter(|h| app.ask.is_none() && app.turns(&h.id).is_some()) {
        let does = match h.running {
            crate::fleet::list::Running::Paused => "resume",
            _ => "pause",
        };
        return format!("enter to open · ctrl+x to {does} or turn off · ? for shortcuts");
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
    if app.ask.is_some() {
        let more = if width >= 80 {
            " · ? for shortcuts"
        } else {
            ""
        };
        return format!("tab to answer · enter opens the session{more}");
    }
    if let Some(f) = flag {
        let rest = match width {
            0..100 => "",
            110.. if app.can_move() => " · ctrl+x to remove · ctrl+g to move",
            _ => " · ctrl+x to remove",
        };
        return format!("enter to open · space to reply · {f}{rest} · ? for shortcuts");
    }
    // Nothing those keys could be for.
    if app.selected.is_none() {
        return "? for shortcuts".into();
    }
    if app.can_move() && width >= 90 {
        return "enter to open · space to reply · ctrl+x to remove · ctrl+g to move · ? for shortcuts"
            .into();
    }
    "enter to open · space to reply · ctrl+x to remove · ? for shortcuts".into()
}

/// What the view says for a moment, in as many rows as it needs: its end is often what to do.
pub(super) fn status_lines(app: &App, now: Instant, width: usize) -> Option<Vec<Line<'static>>> {
    let st = app.status_now(now)?;
    let style = match (st.error, st.good) {
        (true, _) => Style::new().fg(RED),
        (_, true) => Style::new().fg(GREEN),
        _ => grey(),
    };
    let room = width.saturating_sub(2);
    let rows = match st.text.width() <= room {
        true => vec![st.text.clone()],
        false => super::model::wrap(&st.text, room),
    };
    let line = |l: String| Line::styled(format!("  {l}"), style);
    Some(rows.into_iter().map(line).collect())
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
    if !app.connected {
        return Line::styled("  reconnecting…", Style::new().fg(AMBER));
    }
    if let Some(w) = app
        .placement_warning()
        .filter(|_| new_session_footer(app, now))
    {
        return Line::styled(format!("  {w}"), Style::new().fg(AMBER));
    }
    Line::styled(format!("  {}", footer_text(app, now, width, head)), grey())
}

/// The footer is about the task being typed (what [`footer_text`] says as "enter to create").
fn new_session_footer(app: &App, now: Instant) -> bool {
    app.armed(now).is_empty()
        && app.renaming.is_none()
        && !app.peek
        && app.place_pick.is_none()
        && !app.finding
        && !app.esc_armed(now)
        && !app.cleared
        && !app.input.is_empty()
}

/// Claude Code's shortcut table, our additions folded in where it has room, and what only some
/// fleets have at its end.
fn help_cells(app: &App) -> Vec<&'static str> {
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
        "ctrl+p to answer in browser",
    ];
    let automated = match app.selected_session() {
        Some(s) if s.info.automated.is_some() || s.info.handed_over => "opt+a to make yours",
        _ => "opt+a to mark automated",
    };
    let extra = [
        (app.profiles().len() > 1, "opt+p to switch profiles"),
        (app.can_move(), "ctrl+g to move"),
        (app.can_respawn(), "ctrl+l to respawn"),
        (app.can_automate(), automated),
    ];
    cells.extend(extra.iter().filter(|(on, _)| *on).map(|(_, c)| *c));
    cells.push(DISMISS);
    cells
}

/// The rows under the input: the help table's, when it shows, else the hint row or what the view
/// says ([`hint_rows`]).
fn foot_rows(app: &App, now: Instant, width: usize) -> u16 {
    if app.help {
        return help_lines(app, width).len() as u16;
    }
    hint_rows(app, now, width, None).len() as u16
}

fn help_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let cells = help_cells(app);
    let columns = |n: usize| {
        let mut widths = vec![0; n];
        for (i, cell) in cells.iter().enumerate() {
            widths[i % n] = widths[i % n].max(cell.width() + 4);
        }
        widths
    };
    // As many as show whole, the space after the last aside.
    let fits = |w: &Vec<usize>| w.iter().sum::<usize>() <= width + 2;
    let widths = [4, 3].map(columns).into_iter().find(fits);
    let widths = widths.unwrap_or_else(|| columns(2));
    cells
        .chunks(widths.len())
        .map(|row| {
            let mut line = String::from("  ");
            for (cell, w) in row.iter().zip(&widths) {
                line.push_str(&pad(cell, *w));
            }
            Line::styled(truncate(line.trim_end(), width), grey())
        })
        .collect()
}

/// `text` word-wrapped to `width`, with `inline code` spans bold and the backticks dropped.
pub(super) fn wrap_code(text: &str, width: usize) -> Vec<Line<'static>> {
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
        let chars: Vec<char> = word.iter().map(|(c, _)| *c).collect();
        for (from, to) in super::input::wrap_row(&chars, width) {
            let chunk = &word[from..to];
            let cur = lines.last_mut().expect("one line exists");
            let wide = |cells: &[(char, bool)]| {
                let text: String = cells.iter().map(|(c, _)| *c).collect();
                text.width()
            };
            if !cur.is_empty() && wide(cur) + 1 + wide(chunk) > width {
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
    let room = width.saturating_sub(num.width() + state.width() + 2);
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
    let fill = room.saturating_sub(title.width());
    Line::from(vec![
        Span::styled(num, color),
        Span::raw(" "),
        Span::styled(title, title_style),
        Span::raw(" ".repeat(fill + 1)),
        Span::styled(state, color),
    ])
}

/// What the peek box shows above the reply line. `dismissed`: its flag is, and can be taken back.
/// Also how many lines it takes to show the session's news whole, when that is unseen.
fn peek_body(
    s: &FleetSession,
    dismissed: bool,
    width: usize,
) -> (Vec<Line<'static>>, Option<usize>) {
    let mut lines = Vec::new();
    if let Some(f) = &s.info.needs_you {
        let text = format!(
            "{}{}",
            super::model::NEEDS_YOU,
            super::model::plain(&f.what)
        );
        let style = if dismissed {
            grey()
        } else {
            Style::new().fg(AMBER)
        };
        let said = super::model::wrap(&text, width);
        lines.extend((said.into_iter()).map(|l| Line::from(Span::styled(l, style))));
        if f.source == FlagSource::Shell {
            lines.push(Line::styled("read from a waiting script", grey()));
        }
    }
    let told = news::of(&s.info);
    let mut unseen = None;
    if let Some((text, _, seen)) = &told {
        let style = if *seen { grey() } else { Style::new() };
        let said = super::model::wrap(text, width);
        lines.extend((said.into_iter()).map(|l| Line::from(Span::styled(l, style))));
        unseen = (!seen).then_some(lines.len());
    }
    match summary(s) {
        t if t.is_empty() && told.is_some() => {}
        t if t.is_empty() => lines.extend(wrap_code(&s.info.name, width)),
        // Not of one piece with what it told.
        t if unseen.is_some() => {
            let doing = wrap_code(&t, width).into_iter();
            lines.extend(doing.map(|l| l.patch_style(grey())));
        }
        t => lines.extend(wrap_code(&t, width)),
    }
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
    if super::allow::only_there(&s.info) {
        let text = "Its permission prompt can only be answered in the session.";
        let said = super::model::wrap(text, width);
        lines.extend(said.into_iter().map(|l| Line::styled(l, grey())));
    }
    if let Some(c) = super::model::claude_line(&s.info) {
        lines.push(Line::styled(truncate(&c, width), grey()));
    }
    (lines, unseen)
}

/// The plan that a reply answers, in at most `room` lines, and what it lacks then. `None` where nothing
/// of it fits.
fn plan_lines(
    plan: &crate::fleet::proto::OpenPlan,
    width: usize,
    room: usize,
) -> Option<Vec<Line<'static>>> {
    let mut all = Vec::new();
    for line in plan.text.lines() {
        let line = line.replace(crate::fleet::looks::unseen, "");
        let indent = line.chars().take_while(|c| c.is_whitespace()).count();
        let indent = " ".repeat(indent.min(width / 3));
        let said = super::model::wrap(&super::model::plain(&line), width - indent.len());
        if said.is_empty() {
            all.push(Line::default());
        }
        all.extend((said.into_iter()).map(|l| Line::from(format!("{indent}{l}"))));
    }
    let title = Line::styled("Plan to approve:", Style::new().fg(AMBER));
    let room = room.checked_sub(1).filter(|r| *r >= 2)?;
    if all.len() > room || plan.cut {
        let left = all.len().saturating_sub(room - 1);
        all.truncate(room - 1);
        let more = match plan.cut {
            true => "… it goes on: open the session to read all of it".to_owned(),
            false => format!("… {left} more lines: open the session to read them"),
        };
        all.push(Line::styled(truncate(&more, width), Style::new().fg(AMBER)));
    }
    all.insert(0, title);
    Some(all)
}

fn peek_block() -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DARK_GREY))
        .padding(Padding::horizontal(1))
}

/// In the empty reply line under a plan.
const PLAN_REPLY: &str = "yes approves it, anything else says what to change";

/// The peek box's reply line, wrapped like the bottom input. `plan`: it answers a plan.
fn reply_lines(app: &App, plan: bool, width: u16) -> (Vec<Line<'static>>, (usize, usize)) {
    if app.reply.is_empty() {
        let line = Line::from(vec![
            Span::styled("❯ ", grey()),
            Span::styled(if plan { PLAN_REPLY } else { "reply" }, grey()),
        ]);
        return (vec![line], (0, 2));
    }
    wrapped("❯ ", grey(), &app.reply, width)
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
            Span::styled(hint.to_owned(), grey()),
        ]);
        return (vec![line], (0, 2));
    }
    wrapped(prefix, grey(), input, width)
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
    let (cur_line, cur_col) = input.cursor_in(&rows);
    let cur_col = 2 + cur_col;
    let lines = rows
        .iter()
        .enumerate()
        .map(|(n, (a, b))| {
            let lead = if n == 0 {
                Span::styled(prefix, lead_style)
            } else {
                Span::raw("  ")
            };
            let text: String = chars[*a..*b].iter().collect();
            let mut spans = vec![lead];
            spans.extend(super::images::tag_spans(&text, Style::new()));
            Line::from(spans)
        })
        .collect();
    (lines, (cur_line, cur_col))
}

/// Columns a row of an input `width` wide holds after its `❯ ` and a cursor column.
pub fn input_room(width: u16) -> usize {
    (width as usize).saturating_sub(3).max(1)
}

/// The peek box's text width in a terminal `width` wide.
pub fn peek_inner(width: u16) -> u16 {
    width.saturating_sub(4)
}

/// Completions above the prompt, as Claude Code lists them: the picked one marked `❯`, the
/// window following it, `↓ N more` while the list goes on, and at its end `↑ N more`.
fn suggestion_lines(
    list: &[super::model::Suggestion],
    picked: usize,
    window: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let window = window.max(1);
    let start = picked.saturating_sub(window - 1);
    let shown = &list[start.min(list.len())..(start + window).min(list.len())];
    let longest = shown.iter().map(|s| s.text.width()).max().unwrap_or(0);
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
    // The line stays at the end of the list, so that nothing moves.
    let below = list.len().saturating_sub(start + window);
    if below > 0 {
        lines.push(Line::styled(format!("    ↓ {below} more"), grey()));
    } else if start > 0 {
        lines.push(Line::styled(format!("    ↑ {start} more"), grey()));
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

/// The hint row, with where a new session runs on its right while the bottom input shows. What the
/// view says for a moment stands there instead, and can take more rows.
fn hint_rows(app: &App, now: Instant, width: usize, head: Option<&Head>) -> Vec<Line<'static>> {
    let said = match app.opening {
        Some(_) => None,
        None => status_lines(app, now, width),
    };
    let mut lines = said.unwrap_or_else(|| vec![footer(app, now, width, head)]);
    // Nor is there a place while no machine is online.
    let nowhere = app.connected && !app.snap.machines.iter().any(|m| m.online);
    if app.peek
        || app.opening.is_some()
        || app.place_pick.is_some()
        || lines.len() != 1
        || (nowhere && app.input.is_empty())
    {
        return lines;
    }
    let line = &mut lines[0];
    let used = line.width();
    for right in place_tiers(app) {
        let w: usize = right.iter().map(Span::width).sum();
        if used + 2 + w <= width {
            line.spans.push(Span::raw(" ".repeat(width - used - w)));
            line.spans.extend(right);
            break;
        }
    }
    lines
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

/// The rows a box beside the list and the input may have: a third of the window, and less where that
/// leaves the list too few.
fn beside_room(area: Rect, head: u16, foot: u16, input: usize) -> u16 {
    let input = input.min(INPUT_MAX_LINES) as u16 + 2;
    let used = head + foot + input + BESIDE_LIST;
    (area.height / 3).min(area.height.saturating_sub(used))
}

/// The peek box's tallest height in `area` (see [`layout`]).
fn peek_room(area: Rect, head: u16, foot: u16) -> u16 {
    area.height.saturating_sub(head + foot + 3).max(5)
}

/// `head` is the header's height, `peek` the peek box's wanted height (when it shows) and whether it is
/// beside the input; `input` the bottom input's line count, `suggestions` how many completions there
/// are; `foot` the rows under the input ([`foot_rows`]).
fn layout(
    area: Rect,
    head: u16,
    foot: u16,
    peek: Option<(u16, bool)>,
    input: usize,
    suggestions: usize,
) -> Areas {
    let typed = (input.min(INPUT_MAX_LINES) as u16, input.min(1) as u16);
    // The peek box takes the input's place, as in Claude Code.
    let (peek, (input, rules)) = match peek {
        Some((wanted, false)) => (wanted.min(peek_room(area, head, foot)), (0, 0)),
        Some((wanted, true)) => (wanted.min(beside_room(area, head, foot, input)), typed),
        None => (0, typed),
    };
    let [head, list, peek, rule1, input, rule2, foot] = Layout::vertical([
        Constraint::Length(head),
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
    of: super::replies::Shown,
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

/// One frame, worked out once: what goes where, for drawing and for [`Hit`].
struct Model {
    areas: Areas,
    suggestions: Vec<super::model::Suggestion>,
    /// The one picked.
    picked: usize,
    /// None on the machines screen.
    list: Option<List>,
    peek: Option<Peek>,
    ask: Option<super::allow::Drawn>,
    input: (Vec<Line<'static>>, (usize, usize)),
}

/// What the last frame showed where: the links on screen, and the list rows for the mouse and
/// page keys.
#[derive(Clone, Debug, Default)]
pub struct Hit {
    list: Rect,
    offset: usize,
    ids: Vec<Option<RowId>>,
    /// The choices under a permission prompt, line by line, and where those are.
    ask: (Rect, Vec<Option<super::allow::Choice>>),
    pub links: Vec<Link>,
    /// The unseen news on screen.
    pub news: Vec<news::Up>,
    /// Lines of the machines screen that don't fit.
    pub machines_overflow: usize,
    /// What each row of an assistant's list is, while its page is open.
    page: Option<Vec<Option<super::page::Spot>>>,
    /// The same on the way to an assistant's start.
    start: Option<Vec<Option<usize>>>,
}

impl Hit {
    fn of_start(l: &super::start::Layout) -> Hit {
        Hit {
            start: Some(l.spots.clone()),
            ..Hit::default()
        }
    }

    fn of_page(l: &super::page::Layout) -> Hit {
        Hit {
            page: Some(l.spots.clone()),
            links: l.links.clone(),
            ..Hit::default()
        }
    }

    /// What is at column `x`, row `y`: a PR number, a list row, or nothing.
    pub fn at(&self, x: u16, y: u16) -> Pointer {
        if let Some(rows) = &self.start {
            let spot = rows.get(usize::from(y)).copied().flatten();
            return spot.map_or(Pointer::Nothing, Pointer::Start);
        }
        let on = |l: &&Link| y == l.y && x >= l.x && x < l.x + cols(&l.text) as u16;
        if let Some(rows) = &self.page {
            let spot = rows.get(usize::from(y)).cloned().flatten();
            if let Some(l) = self.links.iter().find(on) {
                return Pointer::PageLink(spot, l.url.clone());
            }
            return spot.map_or(Pointer::Nothing, Pointer::Page);
        }
        if let Some(l) = self.links.iter().find(on) {
            return Pointer::Link(l.url.clone());
        }
        let (at_ask, choices) = &self.ask;
        if at_ask.contains((x, y).into()) {
            let on = choices.get((y - at_ask.y) as usize).copied().flatten();
            return on.map_or(Pointer::Nothing, Pointer::Ask);
        }
        if y < self.list.y || y >= self.list.bottom() {
            return Pointer::Nothing;
        }
        let line = (y - self.list.y) as usize;
        match self.ids.get(self.offset + line) {
            Some(Some(id)) => Pointer::Row(id.clone()),
            _ => Pointer::Nothing,
        }
    }

    /// Whether the frame is an assistant's page.
    pub fn on_page(&self) -> bool {
        self.page.is_some()
    }

    /// How many list rows show, for page keys.
    pub fn list_rows(&self) -> usize {
        self.list.height as usize
    }
}

fn model(app: &App, area: Rect, now: Instant, now_ms: u64) -> (Model, Hit) {
    let width = area.width as usize;
    let inner_w = peek_inner(area.width);
    let foot = foot_rows(app, now, width);
    let peeking = app
        .selected_session()
        .filter(|_| app.peek && app.ask.is_none());
    let mut peek_parts = peeking.map(|s| {
        let body = peek_body(s, app.dismissed(s).is_some(), inner_w as usize);
        let plan = super::allow::at_a_plan(&s.info);
        (body, reply_lines(app, plan, inner_w))
    });
    let input = input_lines(app, area.width);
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
        None if app.ask_in() => Vec::new(),
        None => app.suggestions(),
    };
    let head = head_height(app, area.height);
    let ask = app.ask.as_ref().and_then(|a| {
        let room = match app.peek {
            true => peek_room(area, head, foot),
            // Not over what the owner is choosing from.
            false if app.renaming.is_some() || app.help || !suggestions.is_empty() => return None,
            false => beside_room(area, head, foot, input.0.len()),
        };
        let room = room.saturating_sub(2) as usize;
        a.draw(app.peek, inner_w as usize, room, now, now_ms)
    });
    // The reply's completions go in the peek box, under the reply line.
    let (reply_suggestions, suggestions) = if peek_parts.is_some() {
        (suggestions, Vec::new())
    } else {
        (Vec::new(), suggestions)
    };
    // They take what the box has left after its borders, a line of text, the gap and the reply.
    let reply_room = peek_parts.as_ref().map_or(0, |(_, reply)| {
        peek_room(area, head_height(app, area.height), foot)
            .saturating_sub(reply.0.len() as u16 + 4)
    });
    let (reply_window, reply_rows) = fit_suggestions(reply_suggestions.len(), reply_room);
    // Its plan takes what is left.
    let mut shown_plan = None;
    if let (Some(s), Some(((body, _), reply))) = (peeking, peek_parts.as_mut()) {
        let plan = (s.info.plan.as_ref()).filter(|_| super::allow::at_a_plan(&s.info));
        let used = body.len() + reply.0.len() + usize::from(reply_rows) + 3;
        let room = usize::from(peek_room(area, head, foot)).saturating_sub(used);
        let lines = plan.and_then(|p| Some((p, plan_lines(p, inner_w as usize, room)?)));
        if let Some((plan, lines)) = lines {
            body.extend(lines);
            shown_plan = Some(plan.id.clone());
        }
    }
    let wanted = peek_parts
        .as_ref()
        .map(|((body, _), reply)| (body.len() + reply.0.len()) as u16 + reply_rows + 3)
        .or(ask.as_ref().map(|a| a.lines.len() as u16 + 2));
    let areas = layout(
        area,
        head,
        foot,
        wanted.map(|w| (w, !app.peek)),
        input.0.len(),
        suggestions.len(),
    );
    let mut hit = Hit {
        list: areas.list,
        ..Hit::default()
    };
    if let Some(a) = &ask {
        hit.ask = (peek_block().inner(areas.peek), a.choices.clone());
    }
    if app.mode == ViewMode::Machines {
        hit.machines_overflow =
            super::machines::overflow(app, width, areas.list.height as usize, now_ms);
    }
    let list = (app.mode != ViewMode::Machines).then(|| {
        let view = list_view(app, width, now, now_ms);
        let offset = scroll_offset(
            view.selected_line,
            view.selected_last,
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
            });
        }
        let shown = offset..offset + areas.list.height as usize;
        let all = view.news.into_iter();
        let up = all.filter(|(first, last, _)| shown.contains(first) && shown.contains(last));
        hit.news.extend(up.map(|(.., up)| up));
        hit.offset = offset;
        hit.ids = view.ids;
        List {
            lines: view.lines,
            offset,
            rename_cursor: view.rename_cursor,
            selected_head: view.selected_head,
        }
    });
    let peek = peeking.zip(peek_parts).map(|(s, ((body, told), reply))| {
        let inner = peek_block().inner(areas.peek);
        let [text, _gap, reply_area, suggestions] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(reply.0.len() as u16),
            Constraint::Length(reply_rows),
        ])
        .areas(inner);
        if let (Some(n), true) = (
            &s.info.news,
            told.is_some_and(|n| n <= text.height as usize),
        ) {
            hit.news.push(news::Up {
                id: s.info.session_id.clone(),
                at: n.at,
                whole: true,
            });
        }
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
            of: super::replies::Shown {
                session: s.info.session_id.clone(),
                plan: shown_plan.clone(),
            },
            body,
            text,
            reply,
            reply_area,
            suggestions: reply_suggestions,
            window: reply_window,
            suggestions_area: suggestions,
        }
    });
    let model = Model {
        areas,
        suggestions,
        picked,
        list,
        peek,
        ask,
        input,
    };
    (model, hit)
}

/// What a frame of `area` would show where, without drawing it (for mouse events after a key
/// changed the screen within one frame).
pub fn hit(app: &App, area: Rect, now: Instant, now_ms: u64) -> Hit {
    if let Some(l) = super::start::layout(app, area, now, now_ms) {
        return Hit::of_start(&l);
    }
    if let Some(l) = super::page::layout(app, area, now, now_ms) {
        return Hit::of_page(&l);
    }
    model(app, area, now, now_ms).1
}

/// The terminal's cursor at `at` (line, column) of `area`, where that is in it.
fn typed_at(frame: &mut Frame, at: Option<(usize, usize)>, area: Rect) {
    if let Some((line, col)) = at.filter(|(line, _)| *line < area.height as usize) {
        let x = (area.x + col as u16).min(area.right().saturating_sub(1));
        frame.set_cursor_position((x, area.y + line as u16));
    }
}

/// Draw the screen; returns where things went, for links, the mouse and page keys.
pub fn render(frame: &mut Frame, app: &App, now: Instant, now_ms: u64) -> Hit {
    let area = frame.area();
    if let Some(l) = super::start::layout(app, area, now, now_ms) {
        let hit = Hit::of_start(&l);
        super::start::paint(frame, l);
        return hit;
    }
    if let Some(l) = super::page::layout(app, area, now, now_ms) {
        let hit = Hit::of_page(&l);
        super::page::paint(frame, app, l);
        return hit;
    }
    let width = area.width as usize;
    let (m, hit) = model(app, area, now, now_ms);
    let a = &m.areas;

    draw_header(frame, app, a.head);

    if !m.suggestions.is_empty() {
        frame.render_widget(
            Paragraph::new(suggestion_lines(
                &m.suggestions,
                m.picked,
                fit_suggestions(m.suggestions.len(), a.suggestions.height).0,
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
        None => frame.render_widget(
            Paragraph::new(super::machines::visible(
                app,
                width,
                a.list.height as usize,
                now_ms,
            )),
            a.list,
        ),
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

    if let Some(ask) = &app.ask {
        match m.ask {
            Some(d) => {
                let block = peek_block().border_style(Style::new().fg(AMBER));
                let inner = block.inner(a.peek);
                frame.render_widget(block, a.peek);
                ask.drew(&d, inner.height as usize, now);
                typed_at(frame, d.cursor, inner);
                frame.render_widget(Paragraph::new(d.lines), inner);
            }
            None => ask.unseen(),
        }
    }
    if !app.ask_in() {
        match m.peek {
            Some(p) => {
                frame.render_widget(peek_block(), a.peek);
                frame.render_widget(Paragraph::new(p.body), p.text);
                app.replies.drawn.replace(Some(p.of));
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
    }
    let foot = match app.help {
        true => help_lines(app, width),
        false => hint_rows(app, now, width, selected_head.as_ref()),
    };
    frame.render_widget(Paragraph::new(foot), a.foot);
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
        Constraint::Length(head_height(app, area.height)),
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
    use super::super::machines::secrets_login_text;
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
        none.note = Some("to give it one: x".into());
        assert_eq!(
            secrets_login_text(&none),
            (
                "deploy keys: no Bitwarden login · to give it one: x".into(),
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
