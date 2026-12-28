//! Allow and Deny for a session's permission prompt, in the peek box's place.
//!
//! There is no undo, so nothing here is quick by accident: no choice is picked when a prompt comes up,
//! Enter alone does nothing, no letter answers, Allow can be picked only once all of the call was
//! drawn, and what is on the screen never makes way for another prompt but after the owner's own
//! answer or Enter. An answer goes to the very prompt that was drawn. What came of it is said in one
//! line, and never more than is known.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use super::app::{Action, App};
use super::input::Input;
use super::model::{plain, tilde, RowId, ViewMode};
use super::ui::{grey, AMBER, DARK_GREY, GREEN, LAVENDER, RED};
use crate::fleet::prompt::{joins, seen, MAX_WORDS};
use crate::fleet::proto::{
    capability, server_capability, FleetSession, PermissionPrompt, PromptField, PromptGap,
    PromptType, SessionInfo, SessionState, SessionStatus, HINT_BLANK_RUN, HINT_ODD,
};
use crate::util::human_duration;

/// For this long after a prompt was first drawn nothing answers it: a key or click then was meant for
/// what was there before.
const SETTLE: Duration = Duration::from_millis(500);
/// An answer that takes longer says so.
const SLOW: Duration = Duration::from_secs(3);
/// How long until a prompt that couldn't be read is asked for again.
const AGAIN: Duration = Duration::from_secs(5);
/// The most lines that delete are named by number.
const NAMED: usize = 6;
/// The fewest rows of a call that are worth scrolling through.
const LEAST: usize = 3;
/// The fewest columns: an Allow has to say what it holds.
const NARROW: usize = 34;
/// What a session at a permission prompt waits for, as Claude Code says it.
const AT_A_PROMPT: &str = "permission prompt";

const DELETES: Color = Color::Rgb(0xff, 0x8f, 0x86);
const DELETES_BACK: Color = Color::Rgb(0x3d, 0x1c, 0x1a);

fn white() -> Style {
    Style::new().fg(Color::White)
}

fn faint() -> Style {
    Style::new().fg(DARK_GREY)
}

fn amber() -> Style {
    Style::new().fg(AMBER)
}

fn marked() -> Style {
    Style::new().fg(Color::Black).bg(AMBER)
}

/// What can be chosen under a prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Allow,
    Deny,
    Open,
    /// The next prompt, once this one is gone.
    Next,
}

/// What became of an answer.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Taken,
    /// Another answer came first.
    Late,
    /// No such prompt waits there now.
    Gone,
    NoHook,
    Moving,
    Unsupported,
    NotWhole,
    /// The session's machine is away.
    Offline,
    /// It never got to the machine, and why.
    NotSent(String),
    Unsure,
}

/// The owner's answer to a prompt, for the prompt that was drawn and no other.
#[derive(Clone, PartialEq)]
pub struct Answer {
    pub session: String,
    pub id: String,
    pub digest: String,
    pub allow: bool,
    pub words: Option<String>,
}

/// The words are the owner's own.
impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Answer({}, allow: {})", self.id, self.allow)
    }
}

/// One line about what happened, over the prompt that is next.
#[derive(Clone, Debug, PartialEq)]
struct Said {
    mark: (&'static str, Color),
    text: String,
    /// It went as the owner wanted.
    well: bool,
}

/// The box: one prompt of one session.
#[derive(Debug)]
pub struct Ask {
    pub session: String,
    name: String,
    machine: String,
    /// The session's own folder.
    cwd: String,
    id: String,
    /// Which one it is, of how many that wait.
    place: (usize, usize),
    /// An answer went out to it already that may have been taken ([`App::ask_may_count`]).
    may_count: bool,
    said: Option<Said>,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    /// What it asks is on its way, asked for at that time.
    Reading(Option<Instant>),
    /// It couldn't be read, and why.
    Unread(String, Instant),
    Open(Box<Call>),
    /// It waits no more, nothing was sent, and the last that is known of it.
    Gone(Option<Box<Call>>, String),
    /// None is left.
    Done,
}

/// A call as it is drawn, and how far the owner got with it.
#[derive(Debug)]
struct Call {
    prompt: PermissionPrompt,
    body: Vec<Para>,
    /// What the session says it is for: under the call, always in sight, unless it is long.
    says: Option<Para>,
    pick: Cell<Option<Choice>>,
    words: Input,
    sent: Option<(Choice, Instant)>,
    /// The first unit in sight ([`Row::from`]).
    top: usize,
    drawn: Drew,
}

/// What of a call was on the screen.
#[derive(Debug, Default)]
struct Drew {
    /// Since when any of it was.
    since: Cell<Option<Instant>>,
    /// All units before this one were.
    read: Cell<usize>,
    /// The rows and columns it last had.
    size: Cell<(usize, usize)>,
    /// `says` is a part of the body, for want of room.
    all_in_body: Cell<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Look {
    Call,
    /// The name of a field, and other words of the view's own.
    Label,
    /// It may only look like another, or doesn't show by itself.
    Mark,
}

/// A line of the call.
#[derive(Clone, Debug)]
struct Para {
    /// Its number, in a text of several.
    number: Option<usize>,
    /// Not one of the view's own.
    counts: bool,
    deletes: bool,
    cells: Vec<(char, Look)>,
}

/// A row on the screen: a part of a line. A unit is a character, or the end of a line.
struct Row {
    para: usize,
    cells: std::ops::Range<usize>,
    from: usize,
    to: usize,
}

impl Para {
    fn own(words: &str) -> Para {
        Para {
            number: None,
            counts: false,
            deletes: false,
            cells: words.chars().map(|c| (c, Look::Label)).collect(),
        }
    }
}

/// `text` with everything that doesn't show by itself spelled out and marked, and so are the
/// characters that `odd` says of, by their place. One that joins the one before it would be drawn on
/// that, or left out, and make the row wider or narrower than its characters are.
fn cells(text: &str, odd: impl Fn(usize) -> bool) -> Vec<(char, Look)> {
    let mut out = Vec::new();
    for (at, c) in text.chars().enumerate() {
        match c {
            '\t' => out.extend([(' ', Look::Call); 4]),
            c if c == '\n' || !seen(c) || joins(c) => {
                out.extend(spelled(c).chars().map(|c| (c, Look::Mark)));
            }
            c if odd(at) => out.push((c, Look::Mark)),
            c => out.push((c, Look::Call)),
        }
    }
    out
}

fn spelled(c: char) -> String {
    format!("<U+{:04X}>", c as u32)
}

/// A name, `text`, as a part of the view's own line: with nothing in it that could be missed there.
fn shown(text: &str) -> String {
    let (start, end) = (text.len() - text.trim_start().len(), text.trim_end().len());
    let mut out = String::new();
    for (at, c) in text.char_indices() {
        match c == '\t' || (c == ' ' && (at < start || at >= end)) {
            true => out += &spelled(c),
            false => out.extend(
                cells(c.encode_utf8(&mut [0; 4]), |_| false)
                    .iter()
                    .map(|(c, _)| c),
            ),
        }
    }
    out
}

/// The lines of a field: numbered when there are several.
fn lines(f: &PromptField) -> Vec<Para> {
    let several = f.text.contains('\n');
    let mut at = 0;
    let mut out = Vec::new();
    for (n, line) in f.text.split('\n').enumerate() {
        let odd = |i: usize| f.odd.iter().any(|o| o.at == at + i);
        let mut cells = cells(line, odd);
        // Blanks at an edge are easily missed.
        let ends = cells.iter().rev().take_while(|(c, _)| *c == ' ').count();
        let starts = match n {
            0 => cells.iter().take_while(|(c, _)| *c == ' ').count(),
            _ => 0,
        };
        let from = cells.len() - ends;
        for (i, (_, look)) in cells.iter_mut().enumerate() {
            if i < starts || i >= from {
                *look = Look::Mark;
            }
        }
        out.push(Para {
            number: several.then_some(n + 1),
            counts: true,
            deletes: f.deletes.contains(&(n + 1)),
            cells,
        });
        at += line.chars().count() + 1;
    }
    out
}

/// A field under its name. A text that reads like something else keeps its quotes.
fn named(f: &PromptField, name: &str) -> Vec<Para> {
    let look = if f.odd_name { Look::Mark } else { Look::Label };
    let mut lead: Vec<(char, Look)> = shown(name).chars().map(|c| (c, look)).collect();
    lead.extend([(':', Look::Label), (' ', Look::Label)]);
    let mut its = lines(f);
    if its.len() > 1 {
        let mut head = Para::own("");
        head.cells = lead;
        its.insert(0, head);
        return its;
    }
    let reads = f.kind == PromptType::String && {
        let other = serde_json::from_str::<serde_json::Value>(&f.text);
        other.is_ok() || f.text.trim() != f.text
    };
    let quote = reads.then_some(('"', Look::Label));
    if f.text.is_empty() {
        lead.extend("(empty)".chars().map(|c| (c, Look::Label)));
    }
    let p = &mut its[0];
    lead.extend(quote);
    lead.append(&mut p.cells);
    lead.extend(quote);
    p.cells = lead;
    its
}

/// All of the call, and what the session says it is for.
fn body(p: &PermissionPrompt) -> (Vec<Para>, Option<Para>) {
    const MAIN: [&str; 7] = [
        "command",
        "file_path",
        "notebook_path",
        "path",
        "url",
        "query",
        "pattern",
    ];
    let text = |f: &&PromptField| f.kind == PromptType::String && !f.text.is_empty();
    let find = |k: &str| p.input.iter().filter(text).find(|f| f.name == k);
    let main = MAIN.iter().find_map(|k| find(k)).filter(|f| !f.odd_name);
    let mut all = main.map(lines).unwrap_or_default();
    let mut says = None;
    for f in &p.input {
        if main.is_some_and(|m| std::ptr::eq(m, f)) {
            continue;
        }
        let command = ["Bash", "PowerShell"].contains(&p.tool.as_str());
        let mut its = if command && f.name == "description" && text(&f) {
            let mut its = named(f, "It says");
            if its.len() == 1 {
                says = its.pop();
                continue;
            }
            its
        } else {
            named(f, &f.name)
        };
        if !all.is_empty() && (its.len() > 1 || all.last().is_some_and(|p| p.number.is_some())) {
            all.push(Para::own(""));
        }
        all.append(&mut its);
    }
    if p.gap == Some(PromptGap::Cut) {
        all.push(Para::own("…"));
    }
    if all.is_empty() {
        all.push(Para::own("(nothing more)"));
    }
    (all, says)
}

fn units(all: &[Para]) -> usize {
    all.iter().map(|p| p.cells.len() + 1).sum()
}

/// The columns the numbers take.
fn gutter(all: &[Para]) -> usize {
    let most = all.iter().filter_map(|p| p.number).max();
    most.map_or(0, |n| n.to_string().len().max(2) + 1)
}

/// `all` in rows `width` wide, broken after a blank where there is one.
fn rows(all: &[Para], width: usize) -> Vec<Row> {
    let gutter = gutter(all);
    let mut out = Vec::new();
    let mut unit = 0;
    for (para, p) in all.iter().enumerate() {
        let room = match p.number {
            Some(_) => width.saturating_sub(gutter).max(2),
            None => width.max(2),
        };
        let (mut start, mut used, mut blank) = (0, 0, None);
        let mut i = 0;
        while i < p.cells.len() {
            let c = p.cells[i].0;
            let w = c.width().unwrap_or(0);
            if used + w > room && (c != ' ' || p.cells[i].1 == Look::Mark) {
                let end = blank.filter(|b| *b > start).unwrap_or(i);
                out.push(Row {
                    para,
                    cells: start..end,
                    from: unit + start,
                    to: unit + end,
                });
                (start, used, blank) = (end, 0, None);
                i = end;
                continue;
            }
            used += w;
            i += 1;
            if c == ' ' {
                blank = Some(i);
            }
        }
        let len = p.cells.len();
        out.push(Row {
            para,
            cells: start..len,
            from: unit + start,
            to: unit + len + 1,
        });
        unit += len + 1;
    }
    out
}

/// Words in rows `width` wide, each piece in its style.
fn wrap(pieces: &[(String, Style)], width: usize) -> Vec<Line<'static>> {
    let cells: Vec<(char, Style)> = pieces
        .iter()
        .flat_map(|(t, s)| t.chars().map(|c| (c, *s)))
        .collect();
    let para = Para {
        cells: cells.iter().map(|(c, _)| (*c, Look::Call)).collect(),
        ..Para::own("")
    };
    let rows = rows(&[para], width);
    let line = |r: &Row| spans(cells[r.cells.clone()].iter().copied());
    rows.iter().map(|r| Line::from(line(r))).collect()
}

fn spans(cells: impl Iterator<Item = (char, Style)>) -> Vec<Span<'static>> {
    let mut out: Vec<(String, Style)> = Vec::new();
    for (c, style) in cells {
        match out.last_mut() {
            Some((t, s)) if *s == style => t.push(c),
            _ => out.push((c.to_string(), style)),
        }
    }
    out.into_iter().map(|(t, s)| Span::styled(t, s)).collect()
}

/// What the session wants, and wanted.
fn wants(tool: &str) -> (&'static str, bool) {
    match tool {
        "Bash" | "PowerShell" => ("run a command", false),
        "EnterWorktree" => ("enter a worktree", false),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => ("change a file", false),
        "Read" => ("read a file", false),
        "WebFetch" => ("open a web page", false),
        "WebSearch" => ("search the web", false),
        _ => ("use", true),
    }
}

fn nth(n: u32) -> String {
    let end = match (n % 10, n % 100) {
        (1, r) if r != 11 => "st",
        (2, r) if r != 12 => "nd",
        (3, r) if r != 13 => "rd",
        _ => "th",
    };
    format!("{n}{end}")
}

/// The box as it is drawn.
#[derive(Default)]
pub struct Drawn {
    pub lines: Vec<Line<'static>>,
    /// Which choice each line is.
    pub choices: Vec<Option<Choice>>,
    pub cursor: Option<(usize, usize)>,
    /// The units of the call that are in it, its rows and columns, and whether what the session says
    /// is among them.
    sight: Option<(usize, usize, (usize, usize), bool)>,
}

impl Drawn {
    fn push(&mut self, line: Line<'static>) {
        self.lines.push(line);
        self.choices.push(None);
    }

    fn extend(&mut self, lines: Vec<Line<'static>>) {
        lines.into_iter().for_each(|l| self.push(l));
    }
}

impl Call {
    fn new(prompt: PermissionPrompt) -> Call {
        let (body, says) = body(&prompt);
        Call {
            prompt,
            body,
            says,
            pick: Cell::default(),
            words: Input::default(),
            sent: None,
            top: 0,
            drawn: Drew::default(),
        }
    }

    fn choices(&self) -> &'static [Choice] {
        match self.prompt.allowable {
            true => &[Choice::Allow, Choice::Deny, Choice::Open],
            false => &[Choice::Open, Choice::Deny],
        }
    }

    /// The call, with what the session says when that is a part of it.
    fn all(&self, says_too: bool) -> Vec<Para> {
        let mut all = self.body.clone();
        if let Some(s) = self.says.as_ref().filter(|_| says_too) {
            all.extend([Para::own(""), s.clone()]);
        }
        all
    }

    /// Whether all of it was on the screen.
    fn read(&self) -> bool {
        let all = self.all(self.drawn.all_in_body.get());
        self.drawn.since.get().is_some() && self.drawn.read.get() >= units(&all)
    }

    fn can(&self, c: Choice) -> bool {
        c != Choice::Allow || (self.prompt.allowable && self.read() && self.words.is_empty())
    }

    /// Whether it is there for long enough to be answered.
    fn settled(&self, now: Instant) -> bool {
        (self.drawn.since.get()).is_some_and(|at| now.saturating_duration_since(at) >= SETTLE)
    }

    /// Go `by` rows on in the call. Whether there were any.
    fn scroll(&mut self, by: isize) -> bool {
        let (height, width) = self.drawn.size.get();
        if height == 0 {
            return false;
        }
        let rows = rows(&self.all(self.drawn.all_in_body.get()), width);
        let last = rows.len().saturating_sub(height);
        let at = first(&rows, self.top).min(last);
        // Never past what was on the screen: several turns of the wheel may come before it is drawn.
        let seen = first(&rows, self.drawn.read.get()).max(at);
        let to = at.saturating_add_signed(by).min(last).min(seen);
        self.top = rows[to].from;
        to != at
    }

    fn page(&self) -> isize {
        self.drawn.size.get().0.saturating_sub(1).max(1) as isize
    }

    /// The choice after or before the one picked, of those that can be.
    fn step(&mut self, down: bool) {
        let all = self.choices();
        let at = self
            .pick
            .get()
            .and_then(|p| all.iter().position(|c| *c == p));
        let to = match (at, down) {
            // Not past an Allow that isn't there yet: there is more to read.
            (None, true) if self.prompt.allowable && !self.read() => None,
            (None, true) => all.iter().copied().find(|c| self.can(*c)),
            // From the top, where Allow may not be: always the same.
            (None, false) => Some(Choice::Deny),
            (Some(i), true) => {
                let next = all[i + 1..].iter().copied().find(|c| self.can(*c));
                next.or(self.pick.get())
            }
            (Some(i), false) => all[..i].iter().rev().copied().find(|c| self.can(*c)),
        };
        self.pick.set(to);
    }

    fn deletes(&self) -> usize {
        self.prompt.input.iter().map(|f| f.deletes.len()).sum()
    }

    fn allow_words(&self) -> String {
        match self.deletes() {
            0 => "Allow once".into(),
            1 => "Allow once, with the delete".into(),
            n => format!("Allow once, with the {n} deletes"),
        }
    }

    /// What is easily missed in it, a line for each.
    fn notes(&self) -> Vec<String> {
        let p = &self.prompt;
        let mut out = Vec::new();
        // One that is spelled out looks like no other.
        let odd = p.input.iter().flat_map(|f| &f.odd).filter(|o| seen(o.char));
        let (joined, odd): (Vec<&_>, Vec<&_>) = odd.partition(|o| joins(o.char));
        let (joined, odd) = (joined.len(), odd.len());
        let more = p.input.iter().any(|f| f.odd_more);
        let and = if more { ", and more, not marked" } else { "" };
        match odd {
            0 if more => out.push("Letters in it may only look like others, not marked.".into()),
            0 => {}
            1 => out.push(format!("1 letter may only look like another{and}.")),
            n => out.push(format!("{n} letters may only look like others{and}.")),
        }
        match joined {
            0 => {}
            1 => out.push("Spelled out: 1 character that would be drawn on another.".into()),
            n => out.push(format!(
                "Spelled out: {n} characters that would be drawn on others."
            )),
        }
        let mut parts: Vec<&str> = p
            .odd_in
            .iter()
            .map(|part| match part.as_str() {
                "tool" => "the tool's name",
                "cwd" => "the folder",
                "agent" => "the subagent's name",
                _ => "a part of it",
            })
            .collect();
        if p.input.iter().any(|f| f.odd_name) {
            parts.push("a field's name");
        }
        if !parts.is_empty() {
            let parts = parts.join(" and ");
            out.push(format!("A letter in {parts} may only look like another."));
        }
        for h in &p.hints {
            match h.as_str() {
                HINT_ODD => {}
                HINT_BLANK_RUN => out.push("It has a long blank stretch: more comes after.".into()),
                other => out.push(format!("Look closely: {}", plain(&other.replace('_', " ")))),
            }
        }
        out
    }

    fn why_not(&self) -> Option<&'static str> {
        (!self.prompt.allowable).then_some(match self.prompt.gap {
            Some(PromptGap::Cut) => {
                "Too long to show whole here, so it can't be allowed from here."
            }
            Some(PromptGap::Hidden) => {
                "Something in it looks like a password or key and is hidden, so it can't be allowed \
                 from here."
            }
            Some(PromptGap::Unseen) => {
                "It has characters that don't show, so it can't be allowed from here."
            }
            Some(PromptGap::Other) | None => {
                "Not all of it can be shown here, so it can't be allowed from here."
            }
        })
    }
}

/// The row that has the unit `top`.
fn first(rows: &[Row], top: usize) -> usize {
    rows.iter().rposition(|r| r.from <= top).unwrap_or(0)
}

impl Ask {
    fn new(s: &FleetSession, id: String, said: Option<Said>) -> Ask {
        Ask {
            session: s.info.session_id.clone(),
            name: plain(&s.info.name),
            machine: s.machine.clone(),
            cwd: s.info.cwd.clone(),
            id,
            place: (1, 1),
            may_count: false,
            said,
            stage: Stage::Reading(None),
        }
    }

    fn call(&self) -> Option<&Call> {
        match &self.stage {
            Stage::Open(c) => Some(c),
            _ => None,
        }
    }

    fn call_mut(&mut self) -> Option<&mut Call> {
        match &mut self.stage {
            Stage::Open(c) => Some(c),
            _ => None,
        }
    }

    /// Whether an answer is on its way.
    fn sent(&self) -> bool {
        self.call().is_some_and(|c| c.sent.is_some())
    }

    /// Who wants what, a line under it with what else there is to know, and what is easily missed.
    fn head(&self, call: &Call, gone: bool, now_ms: u64, width: usize) -> Vec<Line<'static>> {
        let p = &call.prompt;
        let (what, tool) = wants(&p.tool);
        let bold = white().add_modifier(Modifier::BOLD);
        let verb = if gone { "wanted" } else { "wants" };
        let odd = |part: &str| p.odd_in.iter().any(|o| o == part);
        let mut who = vec![
            (self.name.clone(), bold),
            (format!(" {verb} to {what}"), Style::new()),
        ];
        if tool {
            let style = if odd("tool") { marked() } else { Style::new() };
            who.extend([(" ".into(), Style::new()), (shown(&p.tool), style)]);
        }
        let mut lines = wrap(&who, width);
        let mut under = vec![(format!("{} of {}", self.place.0, self.place.1), grey())];
        let mut add = |text: String, style: Style| {
            under.extend([(" · ".to_owned(), grey()), (text, style)]);
        };
        if let Some(a) = &p.agent {
            let style = if odd("agent") { marked() } else { grey() };
            add(format!("asked by its subagent {}", shown(a)), style);
        }
        if p.cwd != self.cwd || odd("cwd") {
            let style = if odd("cwd") { marked() } else { grey() };
            add(format!("in {}", tilde(&shown(&p.cwd))), style);
        }
        if let Some(b) = p.asked_before.filter(|_| !gone) {
            let mut text = format!("{} time in 10 min", nth(b.times + 1));
            if let Some(at) = b.allowed_at {
                let ago = human_duration(Duration::from_millis(now_ms.saturating_sub(at)));
                text += &format!(", the same as you allowed {ago} ago");
            }
            add(text, grey());
        }
        let deletes: Vec<usize> = (p.input.iter())
            .flat_map(|f| f.deletes.iter().copied())
            .collect();
        if !deletes.is_empty() && !gone {
            let numbers = |of: &[usize]| {
                let all: Vec<_> = of.iter().map(usize::to_string).collect();
                all.join(", ")
            };
            let one = p.input.iter().all(|f| f.deletes.is_empty() || f.lines < 2);
            let text = match deletes.len() {
                1 if one => "this deletes".to_owned(),
                1 => format!("1 line deletes: {}", deletes[0]),
                n if n > NAMED => {
                    let some = numbers(&deletes[..NAMED]);
                    format!("{n} lines delete: {some} and {} more", n - NAMED)
                }
                n => format!("{n} lines delete: {}", numbers(&deletes)),
            };
            add(text, Style::new().fg(RED));
        }
        lines.extend(wrap(&under, width));
        if !gone {
            for n in call.notes() {
                lines.extend(wrap(&[(n, amber())], width));
            }
        }
        lines
    }

    fn said(&self, width: usize) -> Vec<Line<'static>> {
        let Some(said) = &self.said else {
            return Vec::new();
        };
        let style = if said.well { grey() } else { white() };
        let text = wrap(&[(said.text.clone(), style)], width.saturating_sub(2));
        let mark = |n: usize| match n {
            0 => Span::styled(format!("{} ", said.mark.0), Style::new().fg(said.mark.1)),
            _ => Span::raw("  "),
        };
        let mut out: Vec<Line> = text
            .into_iter()
            .enumerate()
            .map(|(n, l)| Line::from([vec![mark(n)], l.spans].concat()))
            .collect();
        if !matches!(self.stage, Stage::Done) {
            out.push(Line::styled("─".repeat(width), faint()));
        }
        out
    }

    /// The box in `width` columns and at most `room` rows; `next` is whose prompt comes after this one.
    pub fn draw(
        &self,
        next: Option<&str>,
        width: usize,
        room: usize,
        now: Instant,
        now_ms: u64,
    ) -> Drawn {
        let mut d = Drawn::default();
        d.extend(self.said(width));
        let who = [
            (self.name.clone(), white().add_modifier(Modifier::BOLD)),
            (" waits at a permission prompt".to_owned(), Style::new()),
        ];
        match &self.stage {
            Stage::Done => {}
            Stage::Reading(_) => {
                d.extend(wrap(&who, width));
                d.push(Line::styled("reading what it asks…", grey()));
            }
            Stage::Unread(why, _) => {
                d.extend(wrap(&who, width));
                let why = format!("What it asks could not be read: {why}");
                d.extend(wrap(&[(why, amber())], width));
                d.push(Line::raw(""));
                let sent = if self.may_count {
                    ""
                } else {
                    "Nothing was sent. "
                };
                d.push(Line::styled(format!("{sent}Trying again…"), grey()));
            }
            Stage::Gone(call, why) => {
                let room = room.saturating_sub(2 * usize::from(next.is_some()));
                self.draw_gone(&mut d, call.as_deref(), why, width, room);
                if let Some(next) = next {
                    d.push(Line::raw(""));
                    let style = Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD);
                    let line = super::model::truncate(&format!("❯ Next: {next}"), width);
                    d.push(Line::styled(line, style));
                    d.choices.pop();
                    d.choices.push(Some(Choice::Next));
                }
            }
            Stage::Open(call) => {
                let whole = self.draw_open(call, width, room, now, now_ms, false);
                let whole = whole.or_else(|| self.draw_open(call, width, room, now, now_ms, true));
                match whole {
                    Some(mut open) => {
                        let above = d.lines.len();
                        d.lines.append(&mut open.lines);
                        d.choices.append(&mut open.choices);
                        d.cursor = open.cursor.map(|(line, col)| (line + above, col));
                        d.sight = open.sight;
                    }
                    None => {
                        d.extend(wrap(&who, width));
                        let small = "Make the window larger to read and answer it here.";
                        d.extend(wrap(&[(small.into(), amber())], width));
                    }
                }
            }
        }
        d
    }

    fn draw_gone(&self, d: &mut Drawn, call: Option<&Call>, why: &str, width: usize, room: usize) {
        if let Some(call) = call {
            d.extend(self.head(call, true, 0, width));
            d.push(Line::raw(""));
            let left = room.saturating_sub(d.lines.len() + 6).max(1);
            let rows = rows(&call.body, width);
            for (n, r) in rows.iter().take(left).enumerate() {
                let cells = &call.body[r.para].cells[r.cells.clone()];
                let text: String = cells.iter().map(|(c, _)| c).collect();
                let last = n + 1 == left && rows.len() > left;
                d.push(Line::styled(if last { "…".into() } else { text }, grey()));
            }
        } else {
            let name = (self.name.clone(), white().add_modifier(Modifier::BOLD));
            let was = (" waited at a permission prompt".to_owned(), Style::new());
            d.extend(wrap(&[name, was], width));
        }
        d.push(Line::raw(""));
        d.extend(wrap(&[(why.to_owned(), white())], width));
        let sent = match self.may_count {
            true => "It may have been your answer.",
            false => "Nothing was sent from here.",
        };
        d.push(Line::styled(sent, grey()));
    }

    /// `None` when there is no room for it. `tight`: with what the session says in the call.
    fn draw_open(
        &self,
        call: &Call,
        width: usize,
        room: usize,
        now: Instant,
        now_ms: u64,
        tight: bool,
    ) -> Option<Drawn> {
        if width < NARROW {
            return None;
        }
        let mut d = Drawn::default();
        let room = room.checked_sub(self.said(width).len())?;
        d.extend(self.head(call, false, now_ms, width));
        d.push(Line::raw(""));

        let mut under: Vec<Line> = Vec::new();
        let says = call.says.as_ref().filter(|_| !tight).map(|s| {
            let style = |look| if look == Look::Mark { marked() } else { grey() };
            let cells: Vec<_> = s.cells.iter().map(|(c, l)| (*c, style(*l))).collect();
            let rows = rows(std::slice::from_ref(s), width);
            let line = |r: &Row| Line::from(spans(cells[r.cells.clone()].iter().copied()));
            rows.iter().map(line).collect::<Vec<_>>()
        });
        if says.as_ref().is_some_and(|s| s.len() > 2) {
            return None;
        }
        if let Some(says) = says {
            under.push(Line::raw(""));
            under.extend(says);
        }
        if let Some(why) = call.why_not() {
            under.push(Line::raw(""));
            under.extend(wrap(&[(why.into(), amber())], width));
        }
        under.push(Line::raw(""));
        // As many rows either way.
        let (choices, _) = self.draw_choices(call, width, now, false);

        let left = room.checked_sub(d.lines.len() + under.len() + choices.len())?;
        let all = call.all(tight);
        let rows = rows(&all, width);
        let fits = rows.len() <= left;
        let height = if fits {
            rows.len()
        } else {
            left.saturating_sub(1)
        };
        // Rather a call to scroll through than one row of it, but whatever fits is fine.
        if !fits && height < if tight { 1 } else { LEAST } {
            return None;
        }
        let top = first(&rows, call.top).min(rows.len() - height);
        let shown = &rows[top..top + height];
        let gutter = gutter(&all);
        for r in shown {
            d.push(row(&all[r.para], r, gutter, width));
        }
        if !fits {
            let number = |i: usize| all[..=i].iter().filter(|p| p.counts).count();
            let (from, to) = (number(shown[0].para).max(1), number(shown[height - 1].para));
            let of = number(all.len() - 1);
            let end = match top + height == rows.len() {
                true if call.prompt.gap == Some(PromptGap::Cut) => "cut here",
                true => "the end",
                false => "↓ reads on, space a page",
            };
            // Of a call that was cut nobody here knows how many it has.
            let more = match call.prompt.gap {
                Some(PromptGap::Cut) => "+",
                _ => "",
            };
            let mut count = format!("lines {from}-{to} of {of}{more} · {end}");
            if count.chars().count() > width {
                count = count.replace(", space a page", "");
            }
            d.push(Line::styled(super::model::truncate(&count, width), grey()));
        }
        d.sight = Some((
            shown[0].from,
            shown[height - 1].to,
            (height, width),
            tight && call.says.is_some(),
        ));
        d.extend(under);
        // With this frame, if not before.
        let before = call.drawn.read.get();
        let now_read = shown[0].from <= before && shown[height - 1].to >= units(&all);
        let read = before >= units(&all) || now_read;
        let (choices, cursor) = self.draw_choices(call, width, now, read);
        let above = d.lines.len();
        for (line, c) in choices {
            d.lines.push(line);
            d.choices.push(c);
        }
        d.cursor = cursor.map(|(line, col)| (above + line, col));
        Some(d)
    }

    #[allow(clippy::type_complexity)]
    fn draw_choices(
        &self,
        call: &Call,
        width: usize,
        now: Instant,
        read: bool,
    ) -> (Vec<(Line<'static>, Option<Choice>)>, Option<(usize, usize)>) {
        let mut out = Vec::new();
        let mut cursor = None;
        if let Some((sent, at)) = call.sent {
            let words = match sent {
                Choice::Allow => call.allow_words(),
                _ => "Deny".into(),
            };
            let style = Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD);
            let line = [
                Span::raw("  "),
                Span::styled(words, style),
                Span::styled("  sent…", grey()),
            ];
            out.push((Line::from(line.to_vec()), None));
            let slow = now.saturating_duration_since(at) >= SLOW;
            let words = if slow {
                "  the session has not taken it yet"
            } else {
                ""
            };
            out.push((Line::styled(words, faint()), None));
            return (out, None);
        }
        for c in call.choices() {
            let on = call.pick.get() == Some(*c);
            let lead = match on {
                true => Span::styled("❯ ", Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD)),
                false => Span::raw("  "),
            };
            let style = match on {
                true => Style::new().fg(LAVENDER).add_modifier(Modifier::BOLD),
                false => Style::new(),
            };
            match c {
                Choice::Allow if !read || !call.words.is_empty() => {
                    let why = match read {
                        false => "after the last line",
                        true => "not with words for a Deny",
                    };
                    let line = Line::styled(format!("  Allow once   {why}"), faint());
                    out.push((line, None));
                }
                Choice::Allow => {
                    let style = match call.deletes() {
                        0 => style,
                        _ => style.fg(RED),
                    };
                    let line = Line::from(vec![lead, Span::styled(call.allow_words(), style)]);
                    out.push((line, Some(*c)));
                }
                Choice::Deny => {
                    let mut line = vec![lead, Span::styled("Deny", style)];
                    if !on && call.words.is_empty() {
                        out.push((Line::from(line), Some(*c)));
                        continue;
                    }
                    line.push(Span::raw("  "));
                    // Under the first word, a column of its own for the cursor.
                    let (indent, at) = (8, out.len());
                    let room = width.saturating_sub(indent + 1).max(1);
                    if call.words.is_empty() {
                        let hint = "type a few words for the session, or none";
                        let hint = match hint.len() > room {
                            true => super::model::truncate("a few words for it, or none", room),
                            false => hint.to_owned(),
                        };
                        line.push(Span::styled(hint, faint()));
                        out.push((Line::from(line), Some(*c)));
                        cursor = Some((at, indent));
                        continue;
                    }
                    let chars: Vec<char> = call.words.text.chars().collect();
                    let rows = call.words.rows(room);
                    let here = call.words.cursor.min(chars.len());
                    let cur = rows.iter().rposition(|(a, _)| *a <= here).unwrap_or(0);
                    for (n, (a, b)) in rows.iter().enumerate() {
                        let text: String = chars[*a..*b].iter().collect();
                        let mut line = match n {
                            0 => std::mem::take(&mut line),
                            _ => vec![Span::raw(" ".repeat(indent))],
                        };
                        line.push(Span::styled(text, white()));
                        out.push((Line::from(line), Some(*c)));
                    }
                    if on {
                        cursor = Some((at + cur, indent + here - rows[cur].0));
                    }
                }
                Choice::Open | Choice::Next => {
                    let line = vec![lead, Span::styled("Open the session ↗", style)];
                    out.push((Line::from(line), Some(*c)));
                }
            }
        }
        (out, cursor)
    }

    /// That `d` was on the screen, in a box of so many rows. Only what is all there counts as shown;
    /// with less than that nothing is picked any more.
    pub fn drew(&self, d: &Drawn, height: usize, now: Instant) {
        let Some(call) = self.call() else { return };
        let at = &call.drawn;
        let Some((from, to, size, says)) = d.sight.filter(|_| height >= d.lines.len()) else {
            call.pick.set(None);
            at.since.set(None);
            return;
        };
        at.size.set(size);
        at.since.set(at.since.get().or(Some(now)));
        // What the session says comes last there, so what was read before it still counts.
        at.all_in_body.set(says);
        if from <= at.read.get() {
            at.read.set(at.read.get().max(to));
        }
    }

    /// The hint line under the box: always what Enter would do.
    pub fn footer(&self, next: bool, width: usize) -> String {
        let close = "esc to close";
        let Some(call) = self.call() else {
            let next = next && matches!(self.stage, Stage::Gone(..));
            return match next {
                true => format!("enter for the next · {close}"),
                false => close.into(),
            };
        };
        if call.sent.is_some() {
            return format!("sent… · {close}");
        }
        let choose = "↑/↓ to choose";
        let enter = match call.pick.get() {
            None => {
                let (height, w) = call.drawn.size.get();
                let rows = rows(&call.all(call.drawn.all_in_body.get()), w);
                let more = first(&rows, call.top) + height < rows.len();
                return match (more, call.drawn.since.get()) {
                    (true, Some(_)) => format!("↓ to read on · ↑ to Deny · {close}"),
                    _ => format!("↓ to choose · {close}"),
                };
            }
            Some(Choice::Allow) => {
                let words = call.allow_words();
                format!("enter to a{}", &words[1..])
            }
            Some(Choice::Deny) if call.words.text.trim().is_empty() => "enter to deny".into(),
            Some(Choice::Deny) => return format!("enter to deny with these words · {close}"),
            Some(Choice::Open | Choice::Next) => "enter to open the session".into(),
        };
        let whole = [
            format!("{enter} · {choose} · {close}"),
            format!("{enter} · {close}"),
        ];
        let fits = whole.into_iter().find(|t| t.chars().count() <= width);
        fits.unwrap_or(enter)
    }
}

/// One row of the call.
fn row(p: &Para, r: &Row, gutter: usize, width: usize) -> Line<'static> {
    let mut out = Vec::new();
    let first = r.cells.start == 0;
    if let Some(n) = p.number {
        let n = if first { n.to_string() } else { String::new() };
        let style = match p.deletes {
            true => Style::new().fg(RED).bg(DELETES_BACK),
            false => faint(),
        };
        out.push(Span::styled(format!("{n:>w$} ", w = gutter - 1), style));
    }
    let call = match p.deletes {
        true => Style::new().fg(DELETES).bg(DELETES_BACK),
        false => white(),
    };
    let style = |look| match look {
        Look::Call => call,
        Look::Label => grey(),
        Look::Mark => marked(),
    };
    let cells = p.cells[r.cells.clone()].iter();
    out.extend(spans(cells.map(|(c, l)| (*c, style(*l)))));
    let mut line = Line::from(out);
    if p.deletes {
        let rest = width.saturating_sub(line.width());
        line.push_span(Span::styled(" ".repeat(rest), call));
    }
    line
}

/// Whether the session is at a permission prompt that nothing here can answer.
pub fn only_there(info: &SessionInfo) -> bool {
    info.prompt_hooks.is_empty()
        && info.status == Some(SessionStatus::Waiting)
        && info.waiting_for.as_deref() == Some(AT_A_PROMPT)
}

impl App {
    /// Whether this view can allow and deny what `s` asks: something waits for that beside its prompt,
    /// and its machine and the fleet server both know how.
    pub fn answerable(&self, s: &FleetSession) -> bool {
        let server =
            (self.snap.server_capabilities.iter()).any(|c| c == server_capability::PROMPT_ANSWERS);
        let machine = self.snap.machines.iter().find(|m| m.name == s.machine);
        let machine = machine
            .is_some_and(|m| (m.capabilities.iter()).any(|c| c == capability::PROMPT_ANSWERS));
        let here = s.offline_since.is_none() && s.info.moving.is_none();
        here && server && machine && !s.info.prompt_hooks.is_empty()
    }

    /// The prompts that wait for an answer, each with its session: the ones this view knows for
    /// longest first.
    fn ask_queue(&self) -> Vec<(String, String)> {
        let mut all: Vec<(usize, String, String)> = Vec::new();
        for s in &self.snap.sessions {
            if !self.answerable(s) || !self.profile.matches(&s.info) {
                continue;
            }
            for id in s.info.prompt_hooks.iter() {
                if !self.ask_done.contains(id) {
                    let known = self.ask_known.iter().position(|k| k == id);
                    let at = known.unwrap_or(usize::MAX);
                    all.push((at, s.info.session_id.clone(), id.clone()));
                }
            }
        }
        all.sort_by_key(|(at, ..)| *at);
        all.into_iter().map(|(_, s, id)| (s, id)).collect()
    }

    fn ask_session(&self, id: &str) -> Option<&FleetSession> {
        (self.snap.sessions.iter()).find(|s| s.info.session_id == id)
    }

    /// Keep the box with the list: one comes up when the peek box is open on a session at a prompt
    /// (and no reply is being typed), and it stays, whatever the list does, until the owner closes it
    /// or goes on.
    pub(super) fn ask_sync(&mut self) {
        let listed: Vec<String> = (self.snap.sessions.iter())
            .flat_map(|s| s.info.prompt_hooks.iter().cloned())
            .collect();
        self.ask_known.retain(|k| listed.contains(k));
        self.ask_done.retain(|k| listed.contains(k));
        for id in listed {
            if !self.ask_known.contains(&id) {
                self.ask_known.push(id);
            }
        }
        if !self.peek || matches!(self.mode, ViewMode::Assistant | ViewMode::Machines) {
            self.ask = None;
            return;
        }
        let queue = self.ask_queue();
        if self.ask.is_none() {
            let s = self.selected_session().filter(|_| self.reply.is_empty());
            let its = |s: &&FleetSession| {
                let id = &s.info.session_id;
                queue.iter().find(|(q, _)| q == id).map(|(_, p)| p.clone())
            };
            self.ask = s.and_then(|s| Some(Ask::new(s, its(&s)?, None)));
        }
        let may_count = self.ask.as_ref().is_some_and(|a| self.ask_may_count(&a.id));
        if let Some(a) = &mut self.ask {
            a.may_count = may_count;
        }
        let Some(ask) = &self.ask else { return };
        if ask.sent() || matches!(ask.stage, Stage::Done) {
            return;
        }
        let at = queue.iter().position(|(_, p)| *p == ask.id);
        let why = at.is_none().then(|| self.ask_gone(ask));
        let ask = self.ask.as_mut().expect("just there");
        if let Some(at) = at {
            ask.place = (at + 1, queue.len());
        }
        if let Some(why) = why.filter(|_| !matches!(ask.stage, Stage::Gone(..))) {
            let was = std::mem::replace(&mut ask.stage, Stage::Done);
            let call = match was {
                Stage::Open(call) => Some(call),
                _ => None,
            };
            ask.stage = Stage::Gone(call, why);
        }
    }

    /// Why the prompt in the box waits no more, as far as the list tells.
    fn ask_gone(&self, ask: &Ask) -> String {
        let Some(s) = self.ask_session(&ask.session) else {
            return "The session is gone from the list.".into();
        };
        if s.offline_since.is_some() {
            return format!("{} can't be reached now.", s.machine);
        }
        if s.info.moving.is_some() {
            return "The session is moving to another machine.".into();
        }
        if only_there(&s.info) || s.info.prompt_hooks.contains(&ask.id) {
            return "It can only be answered in the session now.".into();
        }
        // The session shows it itself once nothing waits beside it any more.
        let subagent = ask.call().is_some_and(|c| c.prompt.agent.is_some());
        let goes_on = s.info.status == Some(SessionStatus::Busy)
            || (s.info.status.is_none() && s.info.state == SessionState::Working);
        match goes_on && !subagent && ask.call().is_some() {
            true => "It was answered already.".into(),
            false => "It no longer waits here.".into(),
        }
    }

    /// The prompt after the one in the box.
    fn ask_next(&self) -> Option<(String, String)> {
        let now = self.ask.as_ref().map(|a| a.id.as_str());
        let queue = self.ask_queue();
        let known = |id: &str| self.ask_known.iter().position(|k| k == id);
        let at = now.and_then(known);
        let after = (queue.iter()).find(|(_, id)| Some(id.as_str()) != now && known(id) > at);
        let first = queue.iter().find(|(_, id)| Some(id.as_str()) != now);
        after.or(first).cloned()
    }

    /// Show the prompt after this one, or that none is left.
    fn ask_go_on(&mut self, said: Option<Said>) {
        let next = self.ask_next();
        let next = next.and_then(|(s, id)| Some((self.ask_session(&s)?.clone(), id)));
        match next {
            Some((s, id)) => {
                self.select(&RowId::Session(s.info.session_id.clone()));
                self.ask = Some(Ask::new(&s, id, said));
            }
            None => {
                if let Some(a) = &mut self.ask {
                    a.stage = Stage::Done;
                    a.said = said;
                }
            }
        }
        self.ask_sync();
    }

    /// The prompt to ask the fleet server for now: its session and its id.
    pub fn ask_wanted(&mut self, now: Instant) -> Option<(String, String)> {
        let ask = self.ask.as_mut()?;
        match &ask.stage {
            Stage::Reading(None) => {}
            Stage::Unread(_, at) if now.saturating_duration_since(*at) >= AGAIN => {}
            _ => return None,
        }
        ask.stage = Stage::Reading(Some(now));
        Some((ask.session.clone(), ask.id.clone()))
    }

    /// What the session's prompts ask, or why that couldn't be read.
    pub fn ask_read(&mut self, id: &str, got: Result<Vec<PermissionPrompt>, String>, now: Instant) {
        let Some(ask) = self.ask.as_mut().filter(|a| a.id == id) else {
            return;
        };
        if !matches!(ask.stage, Stage::Reading(_)) {
            return;
        }
        ask.stage = match got {
            Ok(all) => match all.into_iter().find(|p| p.id == id) {
                Some(p) => Stage::Open(Box::new(Call::new(p))),
                None => Stage::Gone(None, "It no longer waits here.".into()),
            },
            Err(why) => Stage::Unread(why, now),
        };
        self.ask_sync();
    }

    /// What came of the answer to the prompt `id` of the session `name`.
    pub fn ask_answered(&mut self, a: &Answer, name: &str, outcome: Outcome, now: Instant) {
        let here = self.ask.as_ref().is_some_and(|x| x.id == a.id && x.sent());
        let machine = self.ask_session(&a.session).map(|s| s.machine.clone());
        let machine = machine.or_else(|| self.ask.as_ref().map(|x| x.machine.clone()));
        if outcome != Outcome::Unsure {
            if let Some(n) = self.ask_out.get_mut(&a.id) {
                *n = n.saturating_sub(1);
            }
        }
        let earlier = self.ask_may_count(&a.id);
        let machine = machine.unwrap_or_default();
        let said = say(a, &plain(name), &machine, &outcome, earlier);
        // Those are over, whatever the list says yet.
        let over = [
            Outcome::Taken,
            Outcome::Late,
            Outcome::Gone,
            Outcome::NoHook,
        ];
        if over.contains(&outcome) {
            self.ask_done.insert(a.id.clone());
        }
        if !here {
            self.set_status(format!("{} {}", said.mark.0, said.text), !said.well, now);
            return;
        }
        let waits = self.ask_queue().iter().any(|(_, id)| *id == a.id);
        let s = self.ask_session(&a.session).cloned();
        match s.filter(|_| waits) {
            // From the start: what stands there now is what has to be read.
            Some(s) => {
                self.ask = Some(Ask::new(&s, a.id.clone(), Some(said)));
                self.ask_sync();
            }
            None => self.ask_go_on(Some(said)),
        }
    }

    /// Whether an answer went out to the prompt `id` that may have been taken.
    pub(super) fn ask_may_count(&self, id: &str) -> bool {
        self.ask_out.get(id).is_some_and(|n| *n > 0)
    }

    /// Whether there is one to go on to.
    pub(super) fn ask_has_next(&self) -> bool {
        self.ask_next().is_some()
    }

    /// Whose prompt that is.
    pub(super) fn ask_next_name(&self) -> Option<String> {
        let (session, _) = self.ask_next()?;
        Some(plain(&self.ask_session(&session)?.info.name))
    }

    /// Keys while a prompt is in the box; `None` hands the key to the list.
    pub(super) fn ask_key(&mut self, key: KeyEvent, now: Instant) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Esc {
            self.peek = false;
            self.ask = None;
            return Some(Action::None);
        }
        // Those are for the row the cursor is on, which can be another session's.
        if ctrl && matches!(key.code, KeyCode::Char('x' | 't')) {
            return Some(Action::None);
        }
        let ask = self.ask.as_mut()?;
        if matches!(ask.stage, Stage::Gone(..)) && key.code == KeyCode::Enter {
            return Some(self.ask_choose(Choice::Next, now));
        }
        let Some(call) = ask.call_mut().filter(|c| c.sent.is_none()) else {
            return Some(Action::None);
        };
        let deny = call.pick.get() == Some(Choice::Deny);
        match key.code {
            KeyCode::Down if call.pick.get().is_none() && call.scroll(1) => {}
            KeyCode::Up if call.pick.get().is_none() && call.scroll(-1) => {}
            KeyCode::Down => call.step(true),
            KeyCode::Up => call.step(false),
            KeyCode::PageDown => drop(call.scroll(call.page())),
            KeyCode::PageUp => drop(call.scroll(-call.page())),
            KeyCode::Char(' ') if !deny => drop(call.scroll(call.page())),
            _ if deny && super::app::is_newline(key) => {
                if call.words.text.chars().count() < MAX_WORDS {
                    call.words.insert('\n');
                }
            }
            KeyCode::Enter if deny && call.words.continue_line() => {}
            KeyCode::Enter => {
                let pick = call.pick.get();
                return Some(pick.map_or(Action::None, |c| self.ask_choose(c, now)));
            }
            KeyCode::Char(c) if deny && !ctrl && !alt => {
                if call.words.text.chars().count() < MAX_WORDS {
                    call.words.insert(c);
                }
            }
            _ if deny => drop(self.edit_key(key)),
            _ => {}
        }
        Some(Action::None)
    }

    /// Do what `c` says, if it can be done now.
    pub(super) fn ask_choose(&mut self, c: Choice, now: Instant) -> Action {
        let connected = self.connected;
        let gone = |a: &Ask| matches!(a.stage, Stage::Gone(..));
        if c == Choice::Next {
            if self.ask.as_ref().is_some_and(gone) && self.ask_has_next() {
                self.ask_go_on(None);
            }
            return Action::None;
        }
        let Some(ask) = self.ask.as_mut() else {
            return Action::None;
        };
        let (session, name) = (ask.session.clone(), ask.name.clone());
        let id = ask.id.clone();
        let Some(call) = ask.call_mut() else {
            return Action::None;
        };
        if call.sent.is_some() || !call.can(c) || !call.settled(now) {
            return Action::None;
        }
        if c == Choice::Open {
            let s = self.ask_session(&session).cloned();
            self.select(&RowId::Session(session.clone()));
            if self.selected.as_ref().and_then(RowId::session_id) == Some(&session) {
                return self.attach_selected(now);
            }
            self.peek = false;
            return s.map_or(Action::None, Action::Attach);
        }
        if !connected {
            let why = "no connection to the fleet server: it was not sent";
            self.set_status(why, true, now);
            return Action::None;
        }
        call.pick.set(Some(c));
        call.sent = Some((c, now));
        *self.ask_out.entry(id.clone()).or_default() += 1;
        let words = call.words.text.trim();
        let deny = c == Choice::Deny;
        let answer = Answer {
            session,
            id,
            digest: call.prompt.digest.clone(),
            allow: !deny,
            words: (deny && !words.is_empty()).then(|| words.to_owned()),
        };
        Action::Prompt(answer, name)
    }

    /// The wheel over the box reads on, and picks nothing.
    pub(super) fn ask_wheel(&mut self, by: isize) -> bool {
        let Some(ask) = &mut self.ask else {
            return false;
        };
        if let Some(call) = ask.call_mut() {
            call.scroll(by);
        }
        true
    }

    /// Where typed words go while a prompt is in the box: `Some(None)` is nowhere.
    pub(super) fn ask_words(&mut self) -> Option<Option<&mut Input>> {
        let ask = self.ask.as_mut()?;
        let call = ask.call_mut().filter(|c| c.sent.is_none());
        let call = call.filter(|c| c.pick.get() == Some(Choice::Deny));
        Some(call.map(|c| &mut c.words))
    }

    /// Put pasted `text` in the words for a Deny. Whether the box took or dropped it.
    pub(super) fn ask_paste(&mut self, text: &str) -> bool {
        let Some(words) = self.ask_words() else {
            return false;
        };
        if let Some(words) = words {
            let room = MAX_WORDS.saturating_sub(words.text.chars().count());
            let text = text.replace("\r\n", "\n");
            let clean = text.chars().map(|c| match c {
                '\n' => c,
                c if c.is_whitespace() => ' ',
                c => c,
            });
            clean
                .filter(|c| *c == '\n' || !c.is_control())
                .take(room)
                .for_each(|c| words.insert(c));
        }
        true
    }
}

/// What came of an answer, in one line. `earlier`: another one of the owner's went out to the same
/// prompt, and may have been taken.
fn say(a: &Answer, name: &str, machine: &str, outcome: &Outcome, earlier: bool) -> Said {
    let ok = ("✓", GREEN);
    let (no, bad) = (("–", AMBER), ("✗", RED));
    let (mark, text) = match outcome {
        Outcome::Taken => {
            let what = match (a.allow, &a.words) {
                (true, _) => "allowed once · taken, it works again",
                (false, Some(_)) => "denied, with your words · taken",
                (false, None) => "denied · taken",
            };
            (ok, format!("{name} {what}"))
        }
        Outcome::Late => {
            let text = match earlier {
                true => "it was answered already, maybe by your first answer.",
                false => "it was answered already. Yours was not used.",
            };
            (no, format!("{name}: {text}"))
        }
        Outcome::Gone => {
            let text = match earlier {
                true => "it no longer waits there. Your first answer may have counted.",
                false => "it no longer waits there. Yours was not used.",
            };
            (no, format!("{name}: {text}"))
        }
        Outcome::NoHook => {
            let text = "not taken. It may still stand: answer it in the session.";
            (bad, format!("{name}: {text}"))
        }
        Outcome::Moving => {
            let text = "not taken, it is moving to another machine.";
            (bad, format!("{name}: {text}"))
        }
        Outcome::Unsupported => {
            let text = format!("answer it there, {machine} takes no answers from here.");
            (no, format!("{name}: {text}"))
        }
        Outcome::NotWhole => {
            let text = "not all of it can be shown, so it can't be allowed from here.";
            (no, format!("{name}: {text}"))
        }
        Outcome::Offline => {
            let sent = match earlier {
                true => "This one was not sent.",
                false => "Nothing was sent.",
            };
            let text = format!("not taken, {machine} can't be reached. {sent}");
            (bad, format!("{name}: {text}"))
        }
        Outcome::NotSent(why) => {
            let what = match earlier {
                true => "this one was not sent",
                false => "nothing was sent",
            };
            (bad, format!("{name}: {what}, {}", plain(why)))
        }
        Outcome::Unsure => {
            let text = "sent, but nothing shows that it was taken. Look there first.";
            (no, format!("{name}: {text}"))
        }
    };
    Said {
        mark,
        text,
        well: *outcome == Outcome::Taken,
    }
}
