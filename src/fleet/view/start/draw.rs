//! The screens on the way to an assistant, and its row on the list.

use std::time::Instant;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::app::{within, App};
use super::super::model::{age, spinner, wrap};
use super::super::news::cut;
pub(super) use super::super::ui::grey;
use super::super::ui::{AMBER, LAVENDER, RED};
use super::{short, Here, Missing, Row, Screen, Show, SAID_FOR};

/// No text is wider, so that it reads well.
const TEXT: usize = 74;
/// How long a start takes before it is said that it may take a while.
const LONG: std::time::Duration = std::time::Duration::from_secs(10);

/// The screen that is open, as it is drawn.
pub struct Layout {
    lines: Vec<Line<'static>>,
    cursor: Option<(usize, usize)>,
    /// Which choice each row of the window is.
    pub spots: Vec<Option<usize>>,
}

/// How much a part matters where the window is small: those that matter least go first.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub(super) enum Weight {
    Blank,
    What,
    Reads,
    /// A yes covers it.
    Must,
}

#[derive(Default)]
pub(super) struct Text {
    pub now_ms: u64,
    /// There is little room.
    tight: bool,
    rows: Vec<(Line<'static>, Option<usize>, u8)>,
    width: usize,
}

pub(super) fn bold() -> Style {
    Style::new().fg(Color::White).add_modifier(Modifier::BOLD)
}

pub(super) fn amber() -> Style {
    Style::new().fg(AMBER)
}

pub(super) fn lit() -> Style {
    Style::new().fg(LAVENDER)
}

impl Text {
    pub fn push(&mut self, line: Line<'static>, weight: Weight) {
        self.rows.push((line, None, weight as u8));
    }

    /// A row of choice `n`.
    pub fn pick(&mut self, line: Line<'static>, n: usize) {
        self.rows.push((line, Some(n), Weight::Must as u8));
    }

    fn gap(&mut self) {
        self.push(Line::default(), Weight::Blank);
    }

    /// `text`, whose start is `lead` in bold.
    fn say(&mut self, lead: &str, text: &str, style: Style, weight: Weight) {
        for (i, l) in wrap(&format!("{lead}{text}"), self.width)
            .into_iter()
            .enumerate()
        {
            let line = match l.strip_prefix(lead).filter(|_| i == 0 && !lead.is_empty()) {
                Some(rest) => Line::from(vec![
                    Span::styled(lead.to_owned(), bold()),
                    Span::styled(rest.to_owned(), style),
                ]),
                None => Line::styled(l, style),
            };
            self.push(line, weight);
        }
    }

    /// Something to heed, and the one thing to do about it.
    fn heed(&mut self, says: &str, todo: Option<&str>) {
        let room = self.width.saturating_sub(2);
        for (i, l) in wrap(says, room).into_iter().enumerate() {
            let sign = if i == 0 { "! " } else { "  " };
            let line = vec![Span::styled(sign, amber()), Span::styled(l, amber())];
            self.push(Line::from(line), Weight::Must);
        }
        for l in todo.into_iter().flat_map(|t| wrap(t, room)) {
            self.push(Line::styled(format!("  {l}"), bold()), Weight::Must);
        }
    }

    fn field(&mut self, name: &str, is: &str, note: &str, bad: bool) {
        let room = self.width.saturating_sub(15);
        let is = cut(is, room);
        let left = room.saturating_sub(is.width() + 3);
        let note = if left < 8 {
            String::new()
        } else {
            cut(note, left)
        };
        let sign = if bad { "! " } else { "  " };
        self.push(
            Line::from(vec![
                Span::styled(sign, amber()),
                Span::styled(format!("{name:<13}"), grey()),
                Span::styled(is, Style::new().fg(Color::White)),
                Span::raw("   "),
                Span::styled(note, if bad { amber() } else { grey() }),
            ]),
            Weight::Must,
        );
    }

    /// [`Text::field`], of a machine that sleeps: `is` and what that means for it, then the rest in grey.
    fn sleeper(&mut self, name: &str, is: &str, awake: &str, asleep: &str) {
        let used = 15 + is.width() + 3 + awake.width();
        let tail = (used + 3 + asleep.width() <= self.width).then(|| asleep.to_owned());
        let mut spans = vec![
            Span::styled(format!("  {name:<13}"), grey()),
            Span::styled(is.to_owned(), Style::new().fg(Color::White)),
            Span::raw("   "),
        ];
        let room = self.width.saturating_sub(15 + is.width() + 3);
        if awake.width() > room {
            // On a row of its own, never cut: a yes covers it.
            self.push(Line::from(spans), Weight::Must);
            for l in wrap(awake, self.width.saturating_sub(15)) {
                let line = vec![Span::raw(" ".repeat(15)), Span::styled(l, amber())];
                self.push(Line::from(line), Weight::Must);
            }
        } else {
            spans.push(Span::styled(awake.to_owned(), amber()));
            if let Some(t) = &tail {
                spans.push(Span::styled(format!("   {t}"), grey()));
            }
            self.push(Line::from(spans), Weight::Must);
        }
        if tail.is_none() {
            for l in wrap(asleep, self.width.saturating_sub(15)) {
                let line = vec![Span::raw(" ".repeat(15)), Span::styled(l, grey())];
                self.push(Line::from(line), Weight::What);
            }
        }
    }

    fn choice(&mut self, n: usize, r: &Row, at: bool, numbered: bool) {
        let note = match r.at {
            Some(t) => format!("{} ago", age(self.now_ms, Some(t))),
            None => r.note.clone(),
        };
        let sign = if at { "❯ " } else { "  " };
        let says = match numbered {
            true => format!("{}. {}", n + 1, r.says),
            false => r.says.clone(),
        };
        let room = self.width.saturating_sub(2);
        let says = cut(&says, room);
        let left = room.saturating_sub(says.width() + 3);
        let style = match at {
            true => lit(),
            // There is nothing to set up.
            false if r.note == "has one" => grey(),
            false => Style::new(),
        };
        let mut spans = vec![Span::styled(sign, lit()), Span::styled(says.clone(), style)];
        if note.width() <= left && !note.is_empty() {
            let gap = match numbered {
                true => 3,
                // The notes of a list stand under each other.
                false => 44usize
                    .saturating_sub(says.width())
                    .clamp(3, left + 3 - note.width()),
            };
            spans.push(Span::raw(" ".repeat(gap)));
            spans.push(Span::styled(note, grey()));
        }
        self.rows
            .push((Line::from(spans), Some(n), Weight::Must as u8));
    }

    /// Leave out what matters least until `height` rows are enough. Whether something that a yes covers
    /// has no room.
    fn fit(&mut self, height: usize, at: usize) -> bool {
        for weight in [Weight::What, Weight::Reads] {
            if self.rows.len() <= height {
                return false;
            }
            self.rows.retain(|(_, _, w)| *w != weight as u8);
            // One blank row between two parts is enough.
            let mut last = false;
            self.rows.retain(|(_, _, w)| {
                let blank = *w == Weight::Blank as u8;
                !(std::mem::replace(&mut last, blank) && blank)
            });
        }
        while self.rows.len() > height {
            let Some(i) = self.rows.iter().position(|r| r.2 == Weight::Blank as u8) else {
                break;
            };
            self.rows.remove(i);
        }
        let over = self.rows.len().saturating_sub(height);
        // However small it is, the choice under the cursor is there.
        let at = self.rows.iter().position(|r| r.1 == Some(at));
        self.rows.drain(..over.min(at.unwrap_or(over)));
        self.rows.truncate(height);
        over > 0
    }
}

const WHAT: &str = "You say what you want. It starts Claude Code sessions that do the work, sees each one \
                    through until it is merged and released, and asks you only what you must decide. It \
                    writes no code itself.";
/// The same where there is little room.
const WHAT_SHORT: &str = "You say what you want, it runs the Claude Code sessions that do it.";
const PLAN_SHORT: &str = " its sessions count as yours. Pause it or turn it off at any time.";
const READS: (&str, &str) = (
    "First it only reads,",
    " for a few minutes: how work gets done here, the open issues and pull requests, and what your \
     sessions are doing. It changes and starts nothing. Then you get one page to approve.",
);
const PLAN: (&str, &str) = (
    "It uses your Claude plan:",
    " its sessions count as yours. You can pause it or turn it off at any time. It adds no files to the \
     repository.",
);

/// The screen in a window of `area`, if one is open.
pub fn layout(app: &App, area: Rect, now: Instant, now_ms: u64) -> Option<Layout> {
    let s = app.start.screen.as_ref()?;
    let (width, height) = (usize::from(area.width), usize::from(area.height));
    let side = if width < 50 { 0 } else { 2 };
    let hints = side;
    // The box has the list's own columns.
    let boxed = matches!(s.show, Show::Turn(_));
    let side = if boxed { 0 } else { side };
    let inner = width.saturating_sub(2 * side);
    let mut t = Text {
        now_ms,
        width: inner.min(TEXT),
        ..Text::default()
    };
    let choices = app.choices(s);
    // A row stays free on top, and one over the line that says what the keys do.
    let (top, foot) = if height > 12 { (1, 2) } else { (0, 1) };
    let room = height.saturating_sub(top + foot);
    let mut find = None;
    match &s.show {
        Show::Repos => {
            t.width = inner;
            find = repos(&mut t, app, s, &choices, room);
        }
        Show::Machines => {
            let of = s.back.as_ref().and_then(|b| b.project());
            let of = of.map(short).unwrap_or_default();
            t.say(
                "",
                &format!("Run the assistant for {of} on which machine?"),
                bold(),
                Weight::Must,
            );
            t.gap();
            list(&mut t, s, &choices, room.saturating_sub(2));
        }
        Show::Stop(what) => {
            let (title, reads) = (&what.title, what.reads);
            let asks = match reads {
                true => format!("Stop reading {title}?"),
                false => format!("Stop setting up the assistant for {title}?"),
            };
            t.say("", &asks, bold(), Weight::Must);
            t.gap();
            let says = "What it read is dropped, and its row goes. Nothing in the repository was \
                        changed. You can set it up again at any time.";
            t.say("", says, Style::new(), Weight::Must);
            if let Some(why) = &s.trouble {
                t.gap();
                t.heed(why, None);
            }
            t.gap();
            numbered(&mut t, s, &choices);
        }
        Show::Turn(what) => super::turn::draw(&mut t, app, s, what, width),
        Show::About(here) => {
            about(&mut t, app, s, here, &choices, now);
            if t.rows.len() > room {
                (t.tight, t.rows) = (true, Vec::new());
                about(&mut t, app, s, here, &choices, now);
            }
        }
    }
    s.cut.set(t.fit(room, s.at));

    let mut lines = vec![Line::default(); top];
    let mut spots = vec![None; top];
    let mut cursor = None;
    for (i, (mut line, spot, _)) in t.rows.into_iter().enumerate() {
        line.spans.insert(0, Span::raw(" ".repeat(side)));
        if let Some((_, col)) = find.filter(|(at, _)| *at == i) {
            cursor = Some((lines.len(), side + col));
        }
        lines.push(line);
        spots.push(spot);
    }
    if foot > 1 {
        lines.push(Line::default());
    }
    let inner = width.saturating_sub(2 * hints);
    lines.push(hint(app, s, &choices, inner, hints, now));
    lines.truncate(height);
    spots.resize(height, None);
    Some(Layout {
        lines,
        cursor,
        spots,
    })
}

fn numbered(t: &mut Text, s: &Screen, choices: &[Row]) {
    for (i, r) in choices.iter().enumerate() {
        t.choice(i, r, s.at == i && s.going.is_none(), true);
    }
}

/// `choices` in `room` rows, around the cursor.
fn list(t: &mut Text, s: &Screen, choices: &[Row], room: usize) {
    let room = room.max(1);
    let from = (s.at + 1).saturating_sub(room);
    for (i, r) in choices.iter().enumerate().skip(from).take(room) {
        t.choice(i, r, s.at == i, false);
    }
}

fn repos(
    t: &mut Text,
    app: &App,
    s: &Screen,
    choices: &[Row],
    room: usize,
) -> Option<(usize, usize)> {
    let title = "An assistant for which repository?";
    let note = "the ones you worked in, latest first";
    let mut line = vec![Span::styled(title, bold())];
    if title.width() + 3 + note.width() <= t.width {
        line.push(Span::styled(format!("   {note}"), grey()));
    }
    t.push(Line::from(line), Weight::Must);
    t.gap();
    list(t, s, choices, room.saturating_sub(4));
    if choices.is_empty() {
        let none = match (s.find.is_empty(), app.connected) {
            (true, _) => "You have worked in none yet.",
            (false, _) => "None of yours. Type or paste owner/name, as on GitHub.",
        };
        t.say("", none, grey(), Weight::Must);
    }
    t.gap();
    let at = (t.rows.len(), 2 + s.find.text[..byte(&s.find)].width());
    let typed = match s.find.is_empty() {
        true => Span::styled("type to find another, or paste its GitHub link", grey()),
        false => Span::raw(cut(&s.find.text, t.width.saturating_sub(2))),
    };
    let line = Line::from(vec![Span::styled("❯ ", grey()), typed]);
    t.push(line, Weight::Must);
    Some(at)
}

fn byte(i: &super::Input) -> usize {
    let mut all = i.text.char_indices();
    all.nth(i.cursor).map_or(i.text.len(), |(b, _)| b)
}

fn about(t: &mut Text, app: &App, s: &Screen, here: &Here, choices: &[Row], now: Instant) {
    let name = here.name().unwrap_or("a repository");
    t.say(
        "",
        &format!("Set up an assistant for {name}"),
        bold(),
        Weight::Must,
    );
    t.gap();
    let what = if t.tight { WHAT_SHORT } else { WHAT };
    t.say("", what, Style::new(), Weight::What);
    t.gap();
    let c = s.checked.as_ref();
    let stop = c.and_then(|c| c.stop());
    let blocks: Vec<&Missing> = match (c, stop) {
        (_, Some(m)) => vec![m],
        // The plugin has its sentence below.
        (Some(c), None) => c.missing.iter().filter(|m| m.what != "plugin").collect(),
        (None, None) => Vec::new(),
    };
    let about_github = |m: &&Missing| m.what == "github";
    match here {
        Here::Repo(p) => {
            t.field("Repository", p, "", false);
            let machine = c.and_then(|c| c.machine.as_deref());
            let says = c.map(|c| c.says.as_str()).unwrap_or_default();
            match machine {
                Some(m) if stop.is_some_and(|m| about_github(&m)) => {
                    t.field("Runs on", m, "online, but without GitHub", true);
                }
                Some(m) => match c.and_then(|c| c.asleep.as_deref()) {
                    Some(asleep) => t.sleeper("Runs on", m, says, asleep),
                    None => t.field("Runs on", m, says, false),
                },
                None if !app.can_check() => {}
                None if c.is_some() => t.field("Runs on", "no machine for it", "", true),
                None if s.trouble.is_some() => t.field("Runs on", "not known", "", true),
                None => t.field("Runs on", "looking…", "", false),
            }
            // Which of their profiles it gets is theirs to know, where there is more than one.
            if let Some(p) = c.and_then(|c| c.profile.as_ref()) {
                if app.profiles().len() > 1 {
                    t.field("Profile", &app.profile_label(p), "", false);
                }
            }
        }
        Here::Only { name, .. } => t.field("Repository", name, "only on this Mac", true),
        Here::Unpushed { repo, .. } => t.field("Repository", repo, "nothing is pushed yet", true),
        Here::Elsewhere { name, host, .. } => {
            t.field(
                "Repository",
                name,
                &format!("at {host}, not on GitHub"),
                true,
            );
        }
        Here::None => {}
    }
    t.gap();
    if let Some(since) = s.going {
        going(t, app, s, since, now);
        return;
    }
    if let Some(why) = &s.trouble {
        let todo = match here {
            Here::Repo(_) => "Nothing was started.",
            _ => "Look on GitHub whether it is there in part.",
        };
        t.heed(why, s.failed.then_some(todo));
        t.gap();
    }
    match here {
        Here::Repo(_) if !app.can_check() => {
            let says = match app.connected {
                true => "pooltime on your fleet server is too old to set up an assistant.",
                false => "The fleet server doesn't answer.",
            };
            let todo = app.connected.then_some("Update it there: pooltime update");
            t.heed(says, todo);
            t.gap();
        }
        Here::Only { commits, login, .. } => {
            let says = format!(
                "{name} is only on this Mac. The assistant's sessions push their work to GitHub, so that \
                 nothing gets lost, and {name} has no place to push to yet.{}",
                match here.would_be() {
                    Some(_) => " Making one pushes the branch you are on.",
                    None => "",
                }
            );
            let todo = match (commits, login, s.known) {
                (false, ..) => Some("It has no commit yet: make one first, then look again."),
                (true, None, true) => Some("On this Mac: gh auth login, then look again."),
                _ => None,
            };
            t.heed(&says, todo);
            t.gap();
        }
        Here::Unpushed { repo, .. } => {
            let says = format!(
                "{repo} is on GitHub, but nothing was pushed there from here. The assistant would find it \
                 empty."
            );
            t.heed(&says, Some("In this folder: git push -u origin HEAD"));
            t.gap();
        }
        Here::Elsewhere { .. } => {
            let says = format!(
                "pooltime gets a repository only from GitHub, and reads its issues and pull requests \
                 there. An assistant for {name} isn't possible yet."
            );
            t.heed(&says, None);
            t.gap();
        }
        _ => {}
    }
    for m in &blocks {
        t.heed(&m.says, m.todo.as_deref());
        t.gap();
    }
    if let (Some(c), None) = (c, stop) {
        // Where it has to be read what they say yes to, the rest makes room.
        t.say(READS.0, READS.1, Style::new(), Weight::Reads);
        t.gap();
        let plan = if t.tight { PLAN_SHORT } else { PLAN.1 };
        // Nobody starts one without having seen that.
        t.say(PLAN.0, plan, Style::new(), Weight::Must);
        if let Some(m) = c.has("plugin") {
            t.say("", &m.says, Style::new(), Weight::Must);
        }
        t.gap();
        if let Some(open) = c.before {
            let open = match open {
                0 => "nothing open".to_owned(),
                1 => "1 open thing".to_owned(),
                n => format!("{n} open things"),
            };
            // Said here and not beside the choice, where a narrow window drops it.
            let says = format!(
                "{name} had an assistant before, with {open} on its list. \
                 Starting with an empty list deletes that list."
            );
            t.say("", &says, Style::new().fg(Color::White), Weight::Must);
            t.gap();
        }
    }
    numbered(t, s, choices);
}

/// What they pressed is on its way.
fn going(t: &mut Text, app: &App, s: &Screen, since: Instant, now: Instant) {
    let for_ = now.saturating_duration_since(since);
    let sign = spinner(app.tick);
    let Some(b) = s.project().and_then(|p| app.begun(p)) else {
        let text = format!("{sign} Making it on GitHub, and pushing what is in it…");
        t.say("", &text, lit(), Weight::Must);
        return;
    };
    let age = crate::util::human_duration(for_);
    t.say(
        "",
        &format!("{sign} Starting on {} · {age}", b.machine),
        lit(),
        Weight::Must,
    );
    let text = match (b.gets, for_ >= LONG) {
        (true, _) => format!(
            "It gets {} from GitHub first, which can take a few minutes. You can leave: it goes on.",
            b.project
        ),
        (false, true) => "This takes longer than usual. You can leave: it goes on.".into(),
        _ => return,
    };
    t.say("", &text, grey(), Weight::Must);
}

fn hint(
    app: &App,
    s: &Screen,
    choices: &[Row],
    width: usize,
    side: usize,
    now: Instant,
) -> Line<'static> {
    let pad = " ".repeat(side);
    let note = s
        .note
        .as_ref()
        .filter(|(_, at)| within(Some(*at), now, SAID_FOR));
    if let Some((text, _)) = note {
        return Line::styled(
            format!("{pad}{}", cut(text, width)),
            Style::new().fg(Color::White),
        );
    }
    if let Show::Turn(what) = &s.show {
        let does = "↑/↓ to choose · enter to select · esc to cancel";
        let text = super::turn::going(what).unwrap_or_else(|| does.into());
        return Line::styled(format!("{pad}{}", cut(&text, width)), grey());
    }
    if let Some(st) = app.status_now(now) {
        let style = if st.error {
            Style::new().fg(RED)
        } else {
            grey()
        };
        return Line::styled(format!("{pad}{}", cut(&st.text, width)), style);
    }
    let text = match choices.is_empty() {
        true if s.project().is_some_and(|p| app.begun(p).is_some()) => "esc to go back: it goes on",
        true if s.going.is_some() => "esc to go back: it goes on as long as the view is open",
        true => "esc to go back",
        false => "↑/↓ to choose · enter to select · esc to go back",
    };
    Line::styled(format!("{pad}{}", cut(text, width)), grey())
}

pub fn paint(frame: &mut Frame, l: Layout) {
    let area = frame.area();
    if let Some((line, col)) = l
        .cursor
        .filter(|(line, _)| *line < usize::from(area.height))
    {
        let x = (area.x + col as u16).min(area.right().saturating_sub(1));
        frame.set_cursor_position((x, area.y + line as u16));
    }
    frame.render_widget(Paragraph::new(l.lines), area);
}

/// The row of the list that sets one up.
pub fn row(app: &App, width: usize, selected: bool, cursor: bool, now: Instant) -> Line<'static> {
    let (says, note) = match app.start.begun.first() {
        Some(b) => {
            let age = crate::util::human_duration(now.saturating_duration_since(b.since));
            let says = format!("{} {}", spinner(app.tick), short(&b.project));
            (says, format!("starting on {} · {age}", b.machine))
        }
        None => {
            let any = app.heads().iter().any(|h| h.running != super::Running::Off);
            match app.wants_one().and_then(Here::name) {
                Some(name) if app.making_here() => (
                    format!("+ Set up an assistant for {name}"),
                    "its repository is being made on GitHub".into(),
                ),
                Some(name) if app.failed_here() => (
                    format!("+ Set up an assistant for {name}"),
                    "it didn't start: enter says why".into(),
                ),
                Some(name) if app.had_one() => (
                    format!("+ Set up an assistant for {name} again"),
                    "its list is kept".into(),
                ),
                Some(name) => (
                    format!("+ Set up an assistant for {name}"),
                    "you say what you want, it runs the sessions".into(),
                ),
                None if any => (
                    "+ Set up another assistant".into(),
                    "one for each repository".into(),
                ),
                None => (
                    "+ Set up an assistant".into(),
                    "you say what you want, it runs the sessions".into(),
                ),
            }
        }
    };
    let room = width.saturating_sub(2);
    let says = cut(&says, room);
    let note = match says.width() + 3 + note.width() <= room {
        true => format!("   {note}"),
        false => String::new(),
    };
    let style = if selected { lit() } else { Style::new() };
    Line::from(vec![
        Span::styled(if cursor { "❯ " } else { "  " }, lit()),
        Span::styled(says, style),
        Span::styled(note, grey()),
    ])
}
