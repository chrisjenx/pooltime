//! Allow and Deny for a session's permission prompt.
//!
//! The box shows by itself, over the new-session line, while the list's cursor rests on a session at a
//! prompt: small, and with no key of its own but Tab, which steps in. Then ([`App::ask_in`]) it is in
//! the peek box's place and has the keys, until Esc.
//!
//! There is no undo, so nothing here is quick by accident: only Tab picks an Allow by itself, and only
//! where all of the call was on the screen for a while. Otherwise nothing is picked at first, and Enter
//! alone does nothing. No letter answers, and one takes a picked Allow away: words that were meant for
//! the session must not end in a yes ([`App::ask_stray`]). After one ↓ goes to Deny, as the line under
//! the box says, and Tab picks nothing. Allow can be picked only once all of the call was drawn. In
//! the box what is on the screen never makes way for another prompt but after the owner's own answer
//! or Enter. An answer goes to the very prompt that was drawn. What came of it is said in one line, and
//! never more than is known.
//!
//! On the page of an assistant's list ([`super::page`]) a prompt is one of the questions, drawn and
//! answered by the same rules; the page has the keys, and typed words go into its field, never into a
//! yes.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use super::app::{Action, App};
use super::input::Input;
use super::model::{plain, RowId, ViewMode};
use super::ui::{grey, AMBER, DARK_GREY, GREEN, LAVENDER, RED};
use crate::fleet::prompt::{joins, only_spelled, seen, MAX_FIELDS, MAX_SHOWN, MAX_WORDS};
use crate::fleet::proto::{
    capability, server_capability, FleetSession, PermissionPrompt, PromptField, PromptGap,
    PromptType, SessionInfo, SessionState, SessionStatus, HINT_BLANK_RUN, HINT_ODD,
};
use crate::util::human_duration;

/// For this long after a prompt was first drawn nothing answers it: a key or click then was meant for
/// what was there before.
const SETTLE: Duration = Duration::from_millis(500);
/// How long a hint stands in the line under the box.
const HINT: Duration = Duration::from_secs(6);
/// How long the list's cursor rests on a session before what it asks is fetched.
const REST: Duration = Duration::from_millis(150);
/// How long a fetch holds up the next one, at the most: the client gives up on it by then.
const FETCH: Duration = Duration::from_secs(30);
/// An answer that takes longer says so.
const SLOW: Duration = Duration::from_secs(3);
/// How long until a prompt that couldn't be read is asked for again.
const AGAIN: Duration = Duration::from_secs(5);
/// The most lines that delete are named by number.
const NAMED: usize = 6;
/// The fewest rows of a call that are worth scrolling through.
const LEAST: usize = 3;
/// The most rows of a call that is too long to be shown whole.
const FIRST: usize = 8;
/// The most rows of the words for a Deny in sight.
const WORDS: usize = 4;
/// The fewest columns: an Allow has to say what it holds.
const NARROW: usize = 34;
/// What stands for a password that is hidden.
const MASK: &str = "•••";
/// To someone who typed right away, a no most likely.
const HOW_TO_DENY: &str = "no letter answers: ↓ to Deny, then type why";
const HOW_TO_PASTE: &str = "not pasted: ↓ to Deny, then paste";
/// To someone whose `Enter` came too soon.
const NOT_SENT: &str = "not sent: enter again";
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
    /// The session's name, which gives way where there is little room.
    name: String,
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
    /// Who the session runs as there.
    user: String,
    /// The folder that needn't be said ([`App::ask_usual`]).
    usual: Option<String>,
    id: String,
    /// Which one it is, of how many that wait.
    place: (usize, usize),
    /// An answer went out to it already that may have been taken ([`App::ask_may_count`]).
    may_count: bool,
    said: Option<Said>,
    /// Since when it is the one in the box, or the cursor's.
    rests: Option<Instant>,
    /// It stands on a list's page, under a title of its own.
    on_page: bool,
    stage: Stage,
}

#[derive(Debug)]
enum Stage {
    /// What it asks is on its way, asked for at that time.
    Reading(Option<Instant>),
    /// It couldn't be read, and why.
    Unread(String, Instant),
    Open(Box<Call>),
    /// It waits no more, and the last that is known of it.
    Gone(String),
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
    parts: Vec<Part>,
    pick: Cell<Option<Choice>>,
    words: Input,
    sent: Option<(Choice, Instant)>,
    /// When a key or paste came last that does nothing here ([`App::ask_stray`]).
    stray: Option<Instant>,
    /// One of those may have been meant as words: a yes takes an ↑ from Deny from now on.
    worded: bool,
    /// A key came since the last frame, and how many letters.
    keyed: Cell<bool>,
    lettered: Cell<usize>,
    /// What the line under the box says first, for a moment, and since when.
    hint: Option<(&'static str, Instant)>,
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
    /// Since when nothing is left to read, with the box on the screen all the time.
    full: Cell<Option<Instant>>,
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

/// All of the call, or its start where not all of it is known.
struct Body {
    all: Vec<Para>,
    says: Option<Para>,
    parts: Vec<Part>,
}

/// A field in it: the paragraph it begins at, how many lines it has here, and its name if that is
/// said.
#[derive(Debug)]
struct Part {
    at: usize,
    lines: usize,
    name: Option<String>,
}

/// Whether only a part of the call may be here. Of one with something hidden in it an agent of 1.78
/// gives only that as the reason. Its size tells then: all that is shown fills the room for it, but for
/// what is left of a character.
fn cut(p: &PermissionPrompt) -> bool {
    let fields = p.input.iter().map(|f| f.name.len() + f.text.len());
    let agent = p.agent.as_ref().map_or(0, String::len);
    let size = p.tool.len() + p.cwd.len() + agent + fields.sum::<usize>();
    let full = size + 3 >= MAX_SHOWN || p.input.len() >= MAX_FIELDS;
    !p.allowable && (p.gap == Some(PromptGap::Cut) || full)
}

fn body(p: &PermissionPrompt) -> Body {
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
    let mut parts = Vec::from_iter(main.map(|f| Part {
        at: 0,
        lines: f.text.split('\n').count(),
        name: None,
    }));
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
        parts.push(Part {
            at: all.len(),
            lines: f.text.split('\n').count(),
            name: Some(shown(&f.name)),
        });
        all.append(&mut its);
    }
    if cut(p) {
        // No Allow comes of it, so the start will do.
        all.truncate(FIRST * 2);
        all.push(Para::own("…"));
    }
    if all.is_empty() {
        all.push(Para::own(match says {
            None => "No input",
            Some(_) => "(nothing more)",
        }));
    }
    Body { all, says, parts }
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

/// What a session wants that calls `tool`: `wants to run a command`.
pub(super) fn wants_to(tool: &str) -> String {
    match wants(tool) {
        (what, false) => format!("wants to {what}"),
        (what, true) => format!("wants to {what} {}", shown(tool)),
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
    /// For each line that is a part of the call: the line, how many characters stand before that
    /// part in it, the call's whole line, and which of its characters the part is.
    pub call: Vec<(usize, usize, String, std::ops::Range<usize>)>,
    /// The first line of what can be chosen, if that is there.
    pub choose: Option<usize>,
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
        let Body { all, says, parts } = body(&prompt);
        Call {
            prompt,
            body: all,
            says,
            parts,
            pick: Cell::default(),
            words: Input::default(),
            sent: None,
            stray: None,
            worded: false,
            keyed: Cell::default(),
            lettered: Cell::default(),
            hint: None,
            top: 0,
            drawn: Drew::default(),
        }
    }

    fn choices(&self) -> &'static [Choice] {
        match self.prompt.allowable {
            true => &[Choice::Allow, Choice::Deny],
            false => &[Choice::Deny],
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
        // Nothing is to be read for an Allow that can't be.
        if height == 0 || !self.prompt.allowable {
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
                "tool" => ("the tool's name", p.tool.as_str()),
                "cwd" => ("the folder", p.cwd.as_str()),
                "agent" => ("the subagent's name", p.agent.as_deref().unwrap_or("")),
                _ => ("a part of it", ""),
            })
            .filter(|(_, name)| !only_spelled(name))
            .map(|(part, _)| part)
            .collect();
        if (p.input.iter()).any(|f| f.odd_name && !only_spelled(&f.name)) {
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

    fn cut(&self) -> bool {
        cut(&self.prompt)
    }

    /// A key or paste that does nothing here: no Allow stays picked, and none goes out for a moment.
    fn stray(&mut self, now: Instant) {
        self.stray = Some(now);
        if self.pick.get() == Some(Choice::Allow) {
            self.pick.set(None);
        }
    }

    /// Whether `Enter` does what is picked. Not when it came in one go with other keys, as in a paste
    /// that the terminal doesn't tell apart from typing, nor an Allow right after a stray key.
    fn enters(&self, now: Instant) -> bool {
        let stray = (self.stray).is_some_and(|at| now.saturating_duration_since(at) < SETTLE);
        !self.keyed.get() && !(stray && self.pick.get() == Some(Choice::Allow))
    }

    /// What is out of sight of a call of which only the start is shown, up to the paragraph `para`: how
    /// far that is, by the lines' own numbers, and the names of the fields that come after.
    fn rest(&self, para: usize, says_too: bool, width: usize) -> (String, String) {
        let more = if self.cut() { "+" } else { "" };
        let part = self.parts.iter().rfind(|p| p.at <= para);
        let line = self.body.get(para).and_then(|p| p.number);
        let far = match part.zip(line) {
            Some((p, line)) if line < p.lines => format!("lines 1-{line} of {}{more}", p.lines),
            // The last one may not be all there either.
            _ => "only the start of it".to_owned(),
        };
        let its = self.parts.iter().filter(|p| p.at > para);
        let mut its: Vec<&str> = its.filter_map(|p| p.name.as_deref()).collect();
        if says_too && self.says.is_some() {
            its.push("description");
        }
        let list = |n: usize| {
            let left = match its.len() - n {
                0 => String::new(),
                _ if self.cut() => " and more".into(),
                left => format!(" and {left} more"),
            };
            format!("also in it: {}{left}", its[..n].join(", "))
        };
        let fits = (1..=its.len()).rev().map(list);
        let also = match its.is_empty() {
            true => String::new(),
            false => fits
                .clone()
                .find(|t| t.chars().count() <= width)
                .unwrap_or_else(|| super::model::truncate(&list(1), width)),
        };
        (far, also)
    }

    fn why_not(&self) -> Option<&'static str> {
        let p = &self.prompt;
        let masked = p.gap == Some(PromptGap::Hidden)
            || [&p.tool, &p.cwd].iter().any(|t| t.contains(MASK))
            || p.agent.as_ref().is_some_and(|a| a.contains(MASK))
            || (p.input.iter()).any(|f| f.name.contains(MASK) || f.text.contains(MASK));
        (!p.allowable).then_some(match p.gap {
            _ if self.cut() && masked => {
                "Too long to show or check whole here, and something like a password may be hidden, \
                 so it can't be allowed from here."
            }
            _ if self.cut() => {
                "Too long to show or check whole here, so it can't be allowed from here."
            }
            Some(PromptGap::Hidden) => {
                "Something in it looks like a password or key and is hidden, so it can't be allowed \
                 from here."
            }
            Some(PromptGap::Unseen) => {
                "It has characters that don't show, so it can't be allowed from here."
            }
            Some(PromptGap::Cut | PromptGap::Other) | None => {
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
            user: String::new(),
            usual: None,
            id,
            place: (1, 1),
            may_count: false,
            said,
            rests: None,
            on_page: false,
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
    fn head(&self, call: &Call, now_ms: u64, width: usize) -> Vec<Line<'static>> {
        let p = &call.prompt;
        let (what, tool) = wants(&p.tool);
        let bold = white().add_modifier(Modifier::BOLD);
        let odd = |part: &str| p.odd_in.iter().any(|o| o == part);
        let mut who = vec![
            (self.name.clone(), bold),
            (format!(" wants to {what}"), Style::new()),
        ];
        if tool {
            let style = if odd("tool") { marked() } else { Style::new() };
            who.extend([(" ".into(), Style::new()), (shown(&p.tool), style)]);
        }
        let mut lines = match self.on_page {
            true => Vec::new(),
            false => wrap(&who, width),
        };
        let mut under: Vec<(String, Style)> = Vec::new();
        let mut add = |text: String, style: Style| {
            if !under.is_empty() {
                under.push((" · ".to_owned(), grey()));
            }
            under.push((text, style));
        };
        let (at, of) = self.place;
        let place = format!("{at} of {of}");
        let left = lines.first().map_or(0, Line::width) + place.len();
        let left = width.saturating_sub(left);
        match of > 1 && lines.len() == 1 && left > 1 {
            // Each has a row of its own there.
            _ if self.on_page => {}
            true => {
                let place = format!("{}{place}", " ".repeat(left));
                lines[0].push_span(Span::styled(place, grey()));
            }
            false if of > 1 => add(place, grey()),
            false => {}
        }
        if let Some(a) = &p.agent {
            let style = if odd("agent") { marked() } else { grey() };
            add(format!("asked by its subagent {}", shown(a)), style);
        }
        if let Some(b) = p.asked_before {
            // Asked more often than once before, a no may have come after that yes.
            let text = match b.allowed_at.filter(|_| b.times == 1) {
                Some(at) => {
                    let ago = human_duration(Duration::from_millis(now_ms.saturating_sub(at)));
                    match self.on_page {
                        true => format!("You allowed the same {ago} ago"),
                        false => format!("same as you allowed {ago} ago"),
                    }
                }
                None => format!("{} time in 10 min", nth(b.times + 1)),
            };
            add(text, grey());
        }
        // What deletes does it somewhere, and what is usual is a guess.
        if self.usual.as_ref() != Some(&p.cwd) || odd("cwd") || call.deletes() > 0 {
            let style = if odd("cwd") { marked() } else { grey() };
            add(format!("in {}", self.folder(&shown(&p.cwd))), style);
        }
        let deletes: Vec<usize> = (p.input.iter())
            .flat_map(|f| f.deletes.iter().copied())
            .collect();
        if !deletes.is_empty() {
            let numbers = |of: &[usize]| {
                let all: Vec<_> = of.iter().map(usize::to_string).collect();
                all.join(", ")
            };
            let one = p.input.iter().all(|f| f.deletes.is_empty() || f.lines < 2);
            // They were looked for only in what is there of it.
            let least = if call.cut() { "At least " } else { "" };
            let text = match deletes.len() {
                1 if one => "this deletes".to_owned(),
                1 => format!("{least}1 line deletes: {}", deletes[0]),
                n if n > NAMED => {
                    let some = numbers(&deletes[..NAMED]);
                    format!("{least}{n} lines delete: {some} and {} more", n - NAMED)
                }
                n => format!("{least}{n} lines delete: {}", numbers(&deletes)),
            };
            add(text, Style::new().fg(RED));
        }
        if !under.is_empty() {
            lines.extend(wrap(&under, width));
        }
        for n in call.notes() {
            lines.extend(wrap(&[(n, amber())], width));
        }
        lines
    }

    /// `path`, with the home folder of the session, and no other's, as `~`.
    fn folder(&self, path: &str) -> String {
        for homes in ["/Users/", "/home/"] {
            let rest = path.strip_prefix(homes);
            let rest = rest.and_then(|r| r.strip_prefix(self.user.as_str()));
            if let Some(rest) = rest.filter(|r| r.is_empty() || r.starts_with('/')) {
                if !self.user.is_empty() {
                    return format!("~{rest}");
                }
            }
        }
        path.to_owned()
    }

    fn said(&self, width: usize) -> Vec<Line<'static>> {
        let Some(said) = &self.said else {
            return Vec::new();
        };
        let style = if said.well { grey() } else { white() };
        let room = width.saturating_sub(2);
        let name = room.saturating_sub(said.text.chars().count()).max(8);
        let text = format!("{}{}", super::model::truncate(&said.name, name), said.text);
        let mark = |n: usize| match n {
            0 => Span::styled(format!("{} ", said.mark.0), Style::new().fg(said.mark.1)),
            _ => Span::raw("  "),
        };
        wrap(&[(text, style)], room)
            .into_iter()
            .enumerate()
            .map(|(n, l)| Line::from([vec![mark(n)], l.spans].concat()))
            .collect()
    }

    /// The box in `width` columns and at most `room` rows. Not `inside`, it is only there when there is
    /// a call to show and room for it.
    pub fn draw(
        &self,
        inside: bool,
        width: usize,
        room: usize,
        now: Instant,
        now_ms: u64,
    ) -> Option<Drawn> {
        if let Stage::Open(call) = &self.stage {
            let open = self.draw_open(call, width, room, (now, now_ms), inside);
            if open.is_some() || !inside {
                return open;
            }
        } else if !inside {
            return None;
        }
        let mut d = Drawn::default();
        d.extend(self.said(width));
        let title = |d: &mut Drawn, who| match self.on_page {
            true => {}
            false => d.extend(wrap(who, width)),
        };
        let who = [
            (self.name.clone(), white().add_modifier(Modifier::BOLD)),
            (" waits at a permission prompt".to_owned(), Style::new()),
        ];
        match &self.stage {
            Stage::Done => {}
            Stage::Reading(_) => {
                title(&mut d, &who);
                d.push(Line::styled("reading what it asks…", grey()));
            }
            Stage::Unread(why, _) => {
                title(&mut d, &who);
                let why = format!("What it asks could not be read: {why}");
                d.extend(wrap(&[(why, amber())], width));
                let sent = if self.may_count {
                    ""
                } else {
                    "Nothing was sent. "
                };
                d.push(Line::styled(format!("{sent}Trying again…"), grey()));
            }
            Stage::Gone(why) => d.extend(wrap(&[(why.to_owned(), white())], width)),
            Stage::Open(_) => {
                title(&mut d, &who);
                let small = "Make the window larger to read and answer it here.";
                d.extend(wrap(&[(small.into(), amber())], width));
            }
        }
        Some(d)
    }

    /// `None` when there is no room for it. Of the ways to draw it the first counts that has all of the
    /// call in sight, or else the first that has enough of it.
    fn draw_open(
        &self,
        call: &Call,
        width: usize,
        room: usize,
        (now, now_ms): (Instant, u64),
        inside: bool,
    ) -> Option<Drawn> {
        if width < NARROW {
            return None;
        }
        let whole = call.prompt.allowable;
        let head = self.head(call, now_ms, width);
        // On a page what else there is to know comes after the call, over the choices.
        let (head, after) = match self.on_page {
            true => (self.said(width), head),
            false => ([self.said(width), head].concat(), Vec::new()),
        };
        let says: Vec<Line> = (call.says.iter())
            .flat_map(|s| {
                let style = |look| if look == Look::Mark { marked() } else { grey() };
                let cells: Vec<_> = s.cells.iter().map(|(c, l)| (*c, style(*l))).collect();
                let rows = rows(std::slice::from_ref(s), width);
                let line = |r: &Row| Line::from(spans(cells[r.cells.clone()].iter().copied()));
                rows.iter().map(line).collect::<Vec<_>>()
            })
            .collect();
        let mut why: Vec<Line> = Vec::new();
        if let Some(text) = call.why_not() {
            why.extend(wrap(&[(text.into(), amber())], width));
            why.push(Line::styled("→ to open the session", white()));
        }

        // How it is drawn: with blank rows, with what the session says after the call (or as a part of
        // it that scrolls), with the choices, and how many rows of the words for a Deny.
        let mut ways = Vec::new();
        for words in [WORDS, 1] {
            for (says_too, blanks) in [(false, true), (false, false), (true, true), (true, false)] {
                ways.push((blanks, says_too, true, words));
            }
        }
        if !inside {
            ways.extend([(false, false, false, 1), (false, true, false, 1)]);
        }
        // Of a long call that takes a while: once, with and without what the session says.
        let alls = [call.all(false), call.all(true)];
        let texts = alls.each_ref().map(|all| rows(all, width));
        struct Way<'a> {
            blanks: bool,
            says_too: bool,
            choices: bool,
            words: usize,
            left: usize,
            all: &'a [Para],
            rows: &'a [Row],
        }
        let ways: Vec<Way> = (ways.into_iter())
            .filter(|(_, says_too, ..)| match says_too {
                true => !says.is_empty(),
                false => says.len() <= 2,
            })
            .filter_map(|(blanks, says_too, choices, words)| {
                let gap = usize::from(blanks);
                let mut used = head.len() + after.len();
                if !head.is_empty() {
                    used += gap;
                }
                if !says_too {
                    used += says.len();
                }
                if !why.is_empty() {
                    used += gap + why.len();
                }
                if !whole && (call.parts.len() > 1 || call.says.is_some()) {
                    // For what else is in it.
                    used += 1;
                }
                if choices {
                    // As many rows whatever was read.
                    used += gap + self.draw_choices(call, width, now, false, words).0.len();
                }
                let left = room.checked_sub(used)?;
                Some(Way {
                    blanks,
                    says_too,
                    choices,
                    words,
                    left,
                    all: &alls[usize::from(says_too)],
                    rows: &texts[usize::from(says_too)],
                })
            })
            .collect();
        // Of a call that is cut anyway a few rows will do.
        let cut = call.cut();
        let fits = |w: &&Way| w.rows.len() <= w.left && !cut;
        let some = |least: usize| ways.iter().find(|w| w.left > least);
        let way = ways.iter().find(fits).or(some(LEAST)).or(some(1))?;
        let Way {
            blanks,
            says_too,
            all,
            rows,
            ..
        } = way;
        let fits = fits(&way);
        let height = match (fits, whole) {
            (true, _) => rows.len(),
            // A row for how far it is.
            (false, true) => way.left - 1,
            (false, false) => (way.left - 1).min(FIRST).min(rows.len()),
        };

        let mut d = Drawn::default();
        let blank = |d: &mut Drawn| {
            if *blanks {
                d.push(Line::raw(""));
            }
        };
        if !head.is_empty() {
            d.extend(head);
            blank(&mut d);
        }
        let top = match whole {
            true => first(rows, call.top).min(rows.len() - height),
            false => 0,
        };
        let shown = &rows[top..top + height];
        let gutter = gutter(all);
        for r in shown {
            let p = &all[r.para];
            let text = p.cells.iter().map(|c| c.0).collect();
            let before = p.number.map_or(0, |_| gutter);
            d.call.push((d.lines.len(), before, text, r.cells.clone()));
            d.push(row(p, r, gutter, width));
        }
        if !fits {
            let number = |i: usize| all[..=i].iter().filter(|p| p.counts).count();
            let (from, to) = (number(shown[0].para).max(1), number(shown[height - 1].para));
            let (count, also) = match whole {
                true => {
                    let of = number(all.len() - 1);
                    (format!("lines {from}-{to} of {of}"), String::new())
                }
                false => call.rest(shown[height - 1].para, *says_too, width),
            };
            d.push(Line::styled(super::model::truncate(&count, width), grey()));
            if !also.is_empty() {
                d.push(Line::styled(also, grey()));
            }
        }
        d.sight = Some((
            shown[0].from,
            shown[height - 1].to,
            (height, width),
            *says_too && call.says.is_some(),
        ));
        if !says_too {
            d.extend(says);
        }
        d.extend(after);
        if !why.is_empty() {
            blank(&mut d);
            d.extend(why);
        }
        if way.choices {
            blank(&mut d);
            // With this frame, if not before.
            let before = call.drawn.read.get();
            let now_read = shown[0].from <= before && shown[height - 1].to >= units(all);
            let read = before >= units(all) || now_read;
            let (choices, cursor) = self.draw_choices(call, width, now, read, way.words);
            let above = d.lines.len();
            d.choose = Some(above);
            for (line, c) in choices {
                d.lines.push(line);
                d.choices.push(c);
            }
            d.cursor = cursor.map(|(line, col)| (above + line, col));
        }
        Some(d)
    }

    #[allow(clippy::type_complexity)]
    fn draw_choices(
        &self,
        call: &Call,
        width: usize,
        now: Instant,
        read: bool,
        most: usize,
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
            if slow {
                let words = "  the session has not taken it yet";
                out.push((Line::styled(words, faint()), None));
            }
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
                        if self.on_page {
                            line.push(Span::styled("   type on it to say why", grey()));
                        }
                        out.push((Line::from(line), Some(*c)));
                        continue;
                    }
                    line.push(Span::raw("  "));
                    // Under the first word, a column of its own for the cursor.
                    let (indent, at) = (8, out.len());
                    let room = words_room(width);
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
                    // Of many a few around the cursor.
                    let top = match rows.len() > most {
                        true => (cur + 1).saturating_sub(most),
                        false => 0,
                    };
                    for (n, (a, b)) in rows.iter().skip(top).take(most).enumerate() {
                        let text: String = chars[*a..*b].iter().collect();
                        let mut line = match n {
                            0 => std::mem::take(&mut line),
                            _ => vec![Span::raw(" ".repeat(indent))],
                        };
                        line.push(Span::styled(text, white()));
                        out.push((Line::from(line), Some(*c)));
                    }
                    if rows.len() > most {
                        let (from, to, of) = (top + 1, top + most, rows.len());
                        let count = match from == to {
                            true => format!("row {from} of {of}"),
                            false => format!("rows {from}-{to} of {of}"),
                        };
                        let count = format!("{}{count}", " ".repeat(indent));
                        out.push((Line::styled(count, faint()), None));
                    }
                    if on {
                        cursor = Some((at + cur - top, indent + here - rows[cur].0));
                    }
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
            self.unseen();
            return;
        };
        at.size.set(size);
        call.keyed.set(false);
        call.lettered.set(0);
        at.since.set(at.since.get().or(Some(now)));
        // What the session says comes last there, so what was read before it still counts.
        at.all_in_body.set(says);
        if from <= at.read.get() {
            at.read.set(at.read.get().max(to));
        }
        if call.read() {
            at.full.set(at.full.get().or(Some(now)));
        }
    }

    /// That a frame didn't have it, or not all of the box: nothing stays picked, and how long it is
    /// there counts from the start.
    pub fn unseen(&self) {
        if let Some(call) = self.call() {
            call.pick.set(None);
            call.drawn.since.set(None);
            call.drawn.full.set(None);
        }
    }

    /// The hint line under the box: always what Enter would do.
    pub fn footer(&self, next: bool, width: usize, now: Instant) -> String {
        // The longest of these that fits: what is said first counts most.
        let fit = |first: &str, more: &[&str]| {
            let all = |more: &[&str], open: &str| {
                let more = more.iter().map(|m| format!(" · {m}")).collect::<String>();
                format!("{first}{more} · {open}esc")
            };
            let ways = [
                all(more, "→ open the session · "),
                all(more, "→ open · "),
                all(&[], "→ open · "),
                all(&[], ""),
            ];
            let fits = ways.into_iter().find(|t| t.chars().count() <= width);
            fits.unwrap_or_else(|| first.to_owned())
        };
        let Some(call) = self.call() else {
            return match next && matches!(self.stage, Stage::Gone(..)) {
                true => "enter for the next · esc to close".into(),
                false => "esc to close".into(),
            };
        };
        if call.sent.is_some() {
            return "sent… · esc to close".into();
        }
        if let Some((hint, at)) = call.hint {
            if now.saturating_duration_since(at) < HINT {
                return hint.into();
            }
        }
        match call.pick.get() {
            None if call.worded && call.prompt.allowable && !call.read() => {
                fit("↓ deny", &["space to read on"])
            }
            None if call.worded || !call.prompt.allowable => fit("↓ deny", &[]),
            None if !call.read() && call.drawn.since.get().is_some() => {
                fit("↓ to read on", &["↑ deny"])
            }
            None => fit("↓ to choose", &[]),
            Some(Choice::Allow) => {
                let words = call.allow_words();
                fit(&format!("enter to a{}", &words[1..]), &["↓ deny"])
            }
            Some(Choice::Deny) if call.words.text.trim().is_empty() => {
                fit("enter to deny", &["or type why"])
            }
            // There → is for the words.
            Some(Choice::Deny) => "enter to deny with these words · esc".into(),
        }
    }
}

/// The columns for the words of a Deny, in a box of `width`.
fn words_room(width: usize) -> usize {
    width.saturating_sub(9).max(1)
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

/// The worktree that the folder `path` is in, by where they are kept.
fn worktree(path: &str) -> Option<&str> {
    const KEPT: &str = "/.claude/worktrees/";
    let from = path.rfind(KEPT)? + KEPT.len();
    let end = path[from..].find('/').map_or(path.len(), |n| from + n);
    (end > from).then(|| &path[..end])
}

/// Where a session works that is in `cwd` now: a worktree, the folder it was started in, or another.
fn place<'a>(cwd: &'a str, start: &'a str) -> &'a str {
    let within = |f: &str| {
        let rest = cwd.strip_prefix(f);
        !f.is_empty() && rest.is_some_and(|r| r.is_empty() || r.starts_with('/'))
    };
    match worktree(cwd) {
        Some(w) => w,
        None if within(start) => start,
        None => cwd,
    }
}

/// Whether the session is at a permission prompt.
pub fn at_a_prompt(info: &SessionInfo) -> bool {
    let waits = info.status == Some(SessionStatus::Waiting)
        && info.waiting_for.as_deref() == Some(AT_A_PROMPT);
    waits || !info.prompt_hooks.is_empty()
}

/// Whether it is at a plan that a reply can answer ([`SessionInfo::plan`]), with nothing in front.
pub fn at_a_plan(info: &SessionInfo) -> bool {
    info.plan.is_some() && info.prompt_hooks.is_empty()
}

/// Whether it is at one that nothing here can answer.
pub fn only_there(info: &SessionInfo) -> bool {
    info.prompt_hooks.is_empty() && at_a_prompt(info) && !at_a_plan(info)
}

impl App {
    /// Whether the owner is in the box: it has the keys. Otherwise it only shows, and the list has them.
    pub fn ask_in(&self) -> bool {
        self.peek && self.ask.is_some()
    }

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
            // A list's page has only the sessions of its own profile.
            let its = self.on_page() || self.profile.matches(&s.info);
            if !self.answerable(s) || !its {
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

    /// Keep where the sessions work: one may leave its worktree.
    pub(super) fn ask_saw_places(&mut self) {
        let mut before = std::mem::take(&mut self.ask_places);
        for s in &self.snap.sessions {
            let i = &s.info;
            let mut seen = before.remove(&i.session_id).unwrap_or_default();
            if !i.cwd.is_empty() {
                let now = place(&i.cwd, &i.project_dir);
                if !seen.contains(now) {
                    seen.insert(now.to_owned());
                }
            }
            self.ask_places.insert(i.session_id.clone(), seen);
        }
    }

    /// The folder that a prompt of `s` needn't name: the one it is in, if it is not known to work in
    /// any other. One with a worktree has to be in that.
    fn ask_usual(&self, s: &FleetSession) -> Option<String> {
        let (i, start) = (&s.info, s.info.project_dir.as_str());
        let here = place(&i.cwd, start);
        // Not a folder within it.
        if i.cwd.is_empty() || (i.cwd != here && i.cwd != start) {
            return None;
        }
        let its_own = match worktree(start) {
            Some(w) => w == here,
            None => worktree(here).is_some() || (here == start && i.worktree_branch.is_none()),
        };
        let known = |p: &String| p == here || (p == start && worktree(here).is_some());
        let seen = self.ask_places.get(&i.session_id);
        let only = seen.is_none_or(|all| all.iter().all(known));
        (its_own && only).then(|| i.cwd.clone())
    }

    fn ask_session(&self, id: &str) -> Option<&FleetSession> {
        (self.snap.sessions.iter()).find(|s| s.info.session_id == id)
    }

    /// The box beside the list: the first prompt of the session the cursor is on, for as long as it
    /// waits, with nothing picked.
    fn ask_beside(&mut self, queue: &[(String, String)]) {
        let on = self.selected_session().map(|s| s.info.session_id.clone());
        let wants = |(s, id): &&(String, String)| Some(s) == on.as_ref() && !self.ask_going(id);
        let its = queue.iter().find(wants).map(|(_, id)| id.clone());
        let same = self.ask.as_ref().is_some_and(|a| {
            let open = matches!(
                a.stage,
                Stage::Reading(_) | Stage::Unread(..) | Stage::Open(_)
            );
            open && !a.on_page && !a.sent() && Some(&a.id) == its.as_ref()
        });
        if !same {
            self.ask_leave();
            let s = self.selected_session();
            self.ask = s.zip(its).map(|(s, id)| Ask::new(s, id, None));
        }
        if let Some(ask) = &mut self.ask {
            ask.said = None;
            if let Some(call) = ask.call_mut() {
                call.pick.set(None);
                call.words.clear();
                call.top = 0;
            }
        }
    }

    /// Whether an answer to the prompt `id` is on its way: it is not offered again until that is told.
    fn ask_going(&self, id: &str) -> bool {
        self.ask_flying.contains(id)
    }

    /// Take the box away. One with an answer on its way is kept for as long as that is.
    pub(super) fn ask_leave(&mut self) {
        if let Some(ask) = self.ask.take().filter(Ask::sent) {
            self.ask_left.insert(ask.id.clone(), ask);
        }
    }

    /// Step in from the list. Where all of the call was on the screen for long enough, the next key can
    /// allow it (`tab`); else reading goes on from what wasn't there yet.
    pub(super) fn ask_step_in(&mut self, tab: bool, now: Instant) {
        // Only into the one that is the cursor's.
        self.ask_sync();
        if self.ask.is_none() {
            return;
        }
        self.peek = true;
        self.help = false;
        let Some(call) = self.ask.as_mut().and_then(Ask::call_mut).filter(|_| tab) else {
            return;
        };
        let long = |at: &Cell<Option<Instant>>| {
            let at = at.get();
            at.is_some_and(|at| now.saturating_duration_since(at) >= SETTLE)
        };
        if call.can(Choice::Allow) {
            if long(&call.drawn.full) && !call.worded {
                call.pick.set(Some(Choice::Allow));
            }
        } else if long(&call.drawn.since) {
            call.top = call.drawn.read.get();
        } else {
            // It only just came up: nobody read that much.
            call.drawn.read.set(0);
        }
    }

    /// Keep the box with the list. Beside it, it is the cursor's ([`Self::ask_beside`]). In the peek
    /// box's place one comes up when that is open on a session at a prompt (and no reply is being
    /// typed there: one that was begun earlier waits), and it stays, whatever the list does, until the owner closes it or goes on.
    pub(super) fn ask_sync(&mut self) {
        self.reply_follow();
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
        if self.mode == ViewMode::Machines && !self.on_page() {
            self.replies.up = None;
            self.ask_leave();
            return;
        }
        let queue = self.ask_queue();
        if self.on_page() {
            self.ask_on_page();
        } else if !self.peek {
            self.ask_beside(&queue);
        } else if self.ask.is_none() {
            let typing = |s: &&FleetSession| {
                !self.reply.is_empty() && self.replies.up.as_ref() == Some(&s.info.session_id)
            };
            let s = self.selected_session().filter(|s| !typing(s));
            let its = |s: &&FleetSession| {
                let id = &s.info.session_id;
                let its = queue.iter().find(|(q, p)| q == id && !self.ask_going(p));
                its.map(|(_, p)| p.clone())
            };
            let new = s.and_then(|s| Some(Ask::new(s, its(&s)?, None)));
            let on = s.map(|s| s.info.session_id.clone());
            // The one with the answer on its way again, and no place for a reply: typed words could
            // answer the prompt. The list may be without it already.
            let left = (self.ask_left.iter()).filter(|(_, a)| Some(&a.session) == on.as_ref());
            let left = left.map(|(id, _)| id.clone()).min();
            self.ask = new.or_else(|| self.ask_left.remove(&left?));
        }
        let line = self.selected_session();
        let line = line.filter(|_| self.peek && self.ask.is_none());
        self.replies.up = line.map(|s| s.info.session_id.clone());
        let may_count = self.ask.as_ref().is_some_and(|a| self.ask_may_count(&a.id));
        let machine = self.ask.as_ref().map(|a| a.machine.as_str());
        let user = (self.snap.machines.iter()).find(|m| Some(m.name.as_str()) == machine);
        let user = user.map(|m| m.user.clone()).unwrap_or_default();
        let s = self.ask.as_ref().and_then(|a| self.ask_session(&a.session));
        let usual = s.and_then(|s| self.ask_usual(s));
        if let Some(a) = &mut self.ask {
            a.user = user;
            a.usual = usual;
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
            ask.stage = Stage::Gone(why);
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
        let text = match (goes_on && !subagent && ask.call().is_some(), ask.may_count) {
            (true, true) => "It was answered already, maybe by you.",
            (true, false) => "It was answered already.",
            (false, true) => "It no longer waits here. You may have answered it.",
            (false, false) => "It no longer waits here.",
        };
        text.into()
    }

    /// The prompt after the one in the box.
    fn ask_next(&self) -> Option<(String, String)> {
        let now = self.ask.as_ref().map(|a| a.id.as_str());
        let mut queue = self.ask_queue();
        queue.retain(|(_, id)| !self.ask_going(id));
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
        let inside = self.peek || self.on_page();
        let ask = self.ask.as_mut()?;
        let rests = *ask.rests.get_or_insert(now);
        // The cursor may only pass by.
        if !inside && now.saturating_duration_since(rests) < REST {
            return None;
        }
        // One at a time.
        if (self.ask_fetch).is_some_and(|at| now.saturating_duration_since(at) < FETCH) {
            return None;
        }
        match &ask.stage {
            Stage::Reading(None) => {}
            Stage::Unread(_, at) if now.saturating_duration_since(*at) >= AGAIN => {}
            _ => return None,
        }
        ask.stage = Stage::Reading(Some(now));
        self.ask_fetch = Some(now);
        Some((ask.session.clone(), ask.id.clone()))
    }

    /// What the session's prompts ask, or why that couldn't be read.
    pub fn ask_read(&mut self, id: &str, got: Result<Vec<PermissionPrompt>, String>, now: Instant) {
        self.ask_fetch = None;
        // The cursor may be on another by now.
        let Some(ask) = self.ask.as_mut().filter(|a| a.id == id) else {
            return;
        };
        if !matches!(ask.stage, Stage::Reading(_)) {
            return;
        }
        ask.stage = match got {
            Ok(all) => match all.into_iter().find(|p| p.id == id) {
                Some(p) => Stage::Open(Box::new(Call::new(p))),
                None if ask.may_count => {
                    Stage::Gone("It no longer waits here. You may have answered it.".into())
                }
                None => Stage::Gone("It no longer waits here.".into()),
            },
            Err(why) => Stage::Unread(why, now),
        };
        self.ask_sync();
        self.page_prompt_read();
    }

    /// What came of the answer to the prompt `id` of the session `name`.
    pub fn ask_answered(&mut self, a: &Answer, name: &str, outcome: Outcome, now: Instant) {
        self.ask_flying.remove(&a.id);
        self.ask_left.remove(&a.id);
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
        let what = said.text.trim_start_matches([':', ' ']);
        let still = !over.contains(&outcome);
        if self.page_prompt_told(a, what, said.well, still) {
            return;
        }
        if !here {
            let text = format!("{} {}{}", said.mark.0, said.name, said.text);
            self.set_status(text, !said.well, now);
            self.ask_sync();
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

    /// The prompt that stands open on a list's page, and no other.
    fn ask_on_page(&mut self) {
        let its = self.page_prompt();
        let same = (self.ask.as_ref())
            .is_some_and(|a| a.on_page && !a.sent() && its.as_ref().is_some_and(|i| i.1 == a.id));
        if same {
            return;
        }
        self.ask_leave();
        let s = its.and_then(|(s, id)| Some((self.ask_session(&s)?, id)));
        self.ask = s.map(|(s, id)| Ask {
            on_page: true,
            ..Ask::new(s, id, None)
        });
    }

    /// The prompt `id` as it stands open on a list's page.
    fn ask_there(&self, id: &str) -> Option<&Ask> {
        self.ask.as_ref().filter(|a| a.on_page && a.id == id)
    }

    fn ask_there_mut(&mut self, id: &str) -> Option<&mut Call> {
        let ask = self.ask.as_mut().filter(|a| a.on_page && a.id == id);
        ask.and_then(Ask::call_mut)
    }

    /// It, in `width` columns and at most `room` rows.
    pub(super) fn ask_draw(
        &self,
        id: &str,
        (width, room): (usize, usize),
        now: Instant,
        now_ms: u64,
    ) -> Option<Drawn> {
        self.ask_there(id)?.draw(true, width, room, now, now_ms)
    }

    /// That it was on the page's last frame as `d`; without one, or not all of it, it wasn't there.
    pub(super) fn ask_drew(&self, d: Option<&Drawn>, now: Instant) {
        match (&self.ask, d) {
            (Some(a), Some(d)) => a.drew(d, d.lines.len(), now),
            (Some(a), None) => a.unseen(),
            _ => {}
        }
    }

    /// What the session wants, once it was read: `wants to run a command`.
    pub(super) fn ask_wants(&self, id: &str) -> Option<String> {
        let p = &self.ask_there(id)?.call()?.prompt;
        Some(wants_to(&p.tool))
    }

    /// What is picked under it.
    pub(super) fn ask_pick(&self, id: &str) -> Option<Choice> {
        self.ask_there(id)?.call()?.pick.get()
    }

    /// The page's cursor is on `pick`, and `words` stand there for a Deny. Whether that can be picked.
    pub(super) fn ask_put(&mut self, id: &str, pick: Option<Choice>, words: &Input) -> bool {
        let Some(call) = self.ask_there_mut(id) else {
            return pick.is_none();
        };
        call.words = words.clone();
        let can = pick.is_none_or(|p| call.can(p));
        call.pick.set(pick.filter(|_| can));
        can
    }

    /// `↓` or `↑` in it. `None`: it leads out of the prompt.
    pub(super) fn ask_step(&mut self, id: &str, down: bool) -> Option<Option<Choice>> {
        let call = self.ask_there_mut(id)?;
        match (call.pick.get(), down) {
            (None, true) if call.worded => call.pick.set(Some(Choice::Deny)),
            (None, true) if call.scroll(1) => {}
            // Where it can't be read to its end here, the way out is still there.
            (None, true) if call.prompt.allowable && !call.read() => return None,
            (None, false) if call.scroll(-1) => {}
            (None, false) | (Some(Choice::Deny), true) => return None,
            _ => call.step(down),
        }
        Some(call.pick.get())
    }

    /// A page of it on, or back. Whether there was one.
    pub(super) fn ask_turn(&mut self, id: &str, down: bool) -> bool {
        let call = self.ask_there_mut(id);
        call.is_some_and(|c| {
            c.pick.get().is_none() && c.scroll(c.page() * if down { 1 } else { -1 })
        })
    }

    /// Something was typed beside it: as in the box, no Allow stays picked, and the next `↓` goes to
    /// Deny.
    pub(super) fn ask_typed(&mut self, id: &str, now: Instant) {
        if let Some(call) = self.ask_there_mut(id) {
            call.stray(now);
            call.worded = true;
        }
    }

    /// After a key but `Enter`: the next frame shows first what it did.
    pub(super) fn ask_keyed(&mut self) {
        if let Some(call) = self.ask.as_mut().and_then(Ask::call_mut) {
            call.keyed.set(true);
        }
    }

    /// `Enter` (or, with `clicked`, a click) on `c`: the answer that goes out, or `None` when it came
    /// too soon.
    pub(super) fn ask_press(
        &mut self,
        id: &str,
        c: Choice,
        clicked: bool,
        now: Instant,
    ) -> Option<Action> {
        let call = self.ask_there(id)?.call()?;
        if !clicked && !(call.pick.get() == Some(c) && call.enters(now)) {
            return None;
        }
        match self.ask_send(c, now) {
            Action::None => None,
            sent => Some(sent),
        }
    }

    /// What the page's bottom line says of it, the first most important.
    pub(super) fn ask_says(&self, id: &str) -> Vec<String> {
        let Some(call) = self.ask_there(id).and_then(Ask::call) else {
            return Vec::new();
        };
        let say = |all: &[&str]| all.iter().map(|t| (*t).to_owned()).collect();
        match call.pick.get() {
            None if call.worded || !call.prompt.allowable => say(&["↓ to deny"]),
            None if !call.read() => say(&["↓ to read on"]),
            None => say(&["↓ to choose"]),
            Some(Choice::Allow) => vec![format!("enter to a{}", &call.allow_words()[1..])],
            Some(Choice::Deny) if call.words.text.trim().is_empty() => {
                say(&["enter to deny", "or type why"])
            }
            Some(Choice::Deny) => say(&["enter to deny with these words"]),
        }
    }

    /// Whether the prompt `id` still waits for the owner: no answer of theirs is out or was taken.
    pub(super) fn ask_waits(&self, s: &FleetSession, id: &str) -> bool {
        let its = s.info.prompt_hooks.iter().any(|p| p == id);
        its && self.answerable(s) && !self.ask_done.contains(id) && !self.ask_going(id)
    }

    /// Whether an answer went out to the prompt `id` that may have been taken.
    pub(super) fn ask_may_count(&self, id: &str) -> bool {
        self.ask_out.get(id).is_some_and(|n| *n > 0)
    }

    /// Whether no answer is out, nor one whose fate is open or that the list doesn't show yet: another
    /// view in this one's place would know nothing of it. A list that this version can't read never
    /// shows it, so what is known to be over doesn't wait for that.
    pub(super) fn ask_told(&self) -> bool {
        let over = |id: &String| self.ask_done.contains(id) && !self.unreadable;
        let mut waiting = (self.snap.sessions.iter()).flat_map(|s| &s.info.prompt_hooks);
        self.ask_flying.is_empty() && !waiting.any(|id| over(id) || self.ask_may_count(id))
    }

    /// Whether there is one to go on to.
    pub(super) fn ask_has_next(&self) -> bool {
        self.ask_next().is_some()
    }

    /// Something else was on the screen, a session say: what stands in the box has to be there for a
    /// while again.
    pub(super) fn ask_unseen(&self) {
        if let Some(ask) = &self.ask {
            ask.unseen();
        }
    }

    /// Before any key: whether it can be one for the box. Another may be a part of words that were
    /// meant for the session, so an Allow doesn't stay picked and `Enter` after them allows nothing.
    pub(super) fn ask_before(&mut self, key: KeyEvent, now: Instant) {
        let meant = match key.code {
            KeyCode::Enter => key.modifiers.is_empty(),
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::Right | KeyCode::Esc => true,
            // Those are, where there is more to see ([`Self::ask_key`]).
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Char(' ') => true,
            _ => false,
        };
        if !meant {
            self.ask_stray(now);
        }
    }

    /// A key or paste that does nothing in the box, or not what was meant.
    fn ask_stray(&mut self, now: Instant) {
        if self.ask_in() {
            if let Some(call) = self.ask.as_mut().and_then(Ask::call_mut) {
                call.stray(now);
                call.worded = true;
            }
        }
    }

    /// After any key but `Enter`: the next frame shows first what it did.
    pub(super) fn ask_after(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Enter || !self.ask_in() {
            return;
        }
        let Some(call) = self.ask.as_mut().and_then(Ask::call_mut) else {
            return;
        };
        call.keyed.set(true);
        if matches!(key.code, KeyCode::Char(c) if c != ' ') {
            call.lettered.set(call.lettered.get() + 1);
        }
        // With one picked the line says what `Enter` does.
        if call.pick.get().is_some() {
            call.hint = None;
        }
    }

    /// Say `hint` under the box for a moment.
    fn ask_hint(&mut self, hint: &'static str, now: Instant) {
        if let Some(call) = self.ask.as_mut().and_then(Ask::call_mut) {
            call.hint = Some((hint, now));
            self.status = None;
        }
    }

    /// Keys while a prompt is in the box; `None` hands the key to the list.
    pub(super) fn ask_key(&mut self, key: KeyEvent, now: Instant) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.code == KeyCode::Esc {
            // It goes on beside the list, with nothing picked.
            self.peek = false;
            return Some(Action::None);
        }
        // Those are for the row the cursor is on, which can be another session's.
        if ctrl && matches!(key.code, KeyCode::Char('x' | 't')) {
            return Some(Action::None);
        }
        let ask = self.ask.as_mut()?;
        if matches!(ask.stage, Stage::Gone(..)) && key.code == KeyCode::Enter {
            if self.ask_has_next() {
                self.ask_go_on(None);
            }
            return Some(Action::None);
        }
        let Some(call) = ask.call_mut().filter(|c| c.sent.is_none()) else {
            return Some(Action::None);
        };
        let deny = call.pick.get() == Some(Choice::Deny);
        let words = words_room(call.drawn.size.get().1);
        match key.code {
            KeyCode::Right if !deny || call.words.is_empty() => {
                return Some(self.ask_open(now));
            }
            KeyCode::Down if deny && call.words.down(words) => {}
            KeyCode::Up if deny && call.words.up(words) => {}
            // As the hint says, also where there is more to read.
            KeyCode::Down if call.worded && call.pick.get().is_none() => {
                call.pick.set(Some(Choice::Deny));
            }
            KeyCode::Tab if call.worded && call.pick.get().is_none() => {}
            KeyCode::Down | KeyCode::Tab if call.pick.get().is_none() && call.scroll(1) => {}
            KeyCode::Up if call.pick.get().is_none() && call.scroll(-1) => {}
            KeyCode::Down | KeyCode::Tab => call.step(true),
            KeyCode::Up => call.step(false),
            KeyCode::PageDown | KeyCode::PageUp => {
                let down = key.code == KeyCode::PageDown;
                let by = call.page() * if down { 1 } else { -1 };
                // No text is made of those, so an Allow that is picked now can go out at once.
                if !call.scroll(by) && call.pick.get() == Some(Choice::Allow) {
                    call.pick.set(None);
                }
            }
            KeyCode::Char(' ') if !deny => {
                if call.pick.get().is_some() || !call.scroll(call.page()) {
                    call.stray(now);
                }
            }
            _ if deny && super::app::is_newline(key) => {
                if call.words.text.chars().count() < MAX_WORDS {
                    call.words.insert('\n');
                }
            }
            KeyCode::Enter if deny && call.words.continue_line() => {}
            KeyCode::Enter => {
                let Some(pick) = call.pick.get() else {
                    return Some(Action::None);
                };
                if call.enters(now) && call.settled(now) {
                    return Some(self.ask_choose(pick, now));
                }
                // One of a paste isn't the owner's. The last letter alone may come with theirs.
                if call.lettered.get() < 2 {
                    self.ask_hint(NOT_SENT, now);
                }
            }
            KeyCode::Char(c) if deny && !ctrl && !alt => {
                if call.words.text.chars().count() < MAX_WORDS {
                    call.words.insert(c);
                }
            }
            _ if deny => drop(self.edit_key(key)),
            KeyCode::Char(c) if !ctrl && !alt && c != ' ' => {
                self.ask_hint(HOW_TO_DENY, now);
            }
            _ => {}
        }
        Some(Action::None)
    }

    /// Do what `c` says, if it can be done now.
    pub(super) fn ask_choose(&mut self, c: Choice, now: Instant) -> Action {
        // A click on the box beside the list: it may have come up under the pointer just now.
        if !self.peek {
            self.ask_step_in(false, now);
            return Action::None;
        }
        self.ask_send(c, now)
    }

    fn ask_send(&mut self, c: Choice, now: Instant) -> Action {
        let connected = self.connected;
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
        if !connected {
            let why = "no connection to the fleet server: it was not sent";
            self.set_status(why, true, now);
            return Action::None;
        }
        call.pick.set(Some(c));
        call.sent = Some((c, now));
        *self.ask_out.entry(id.clone()).or_default() += 1;
        self.ask_flying.insert(id.clone());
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

    /// Open the box's session. Back from there the box is beside the list again.
    fn ask_open(&mut self, now: Instant) -> Action {
        let Some(id) = self.ask.as_ref().map(|a| a.session.clone()) else {
            return Action::None;
        };
        let s = self.ask_session(&id).cloned();
        self.peek = false;
        self.select(&RowId::Session(id.clone()));
        if self.selected.as_ref().and_then(RowId::session_id) == Some(&id) {
            return self.attach_selected(now);
        }
        s.map_or(Action::None, Action::Attach)
    }

    /// The wheel over the box reads on, and picks nothing.
    pub(super) fn ask_wheel(&mut self, by: isize) -> bool {
        if !self.ask_in() {
            return false;
        }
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
        if !self.ask_in() {
            return None;
        }
        let ask = self.ask.as_mut()?;
        let call = ask.call_mut().filter(|c| c.sent.is_none());
        let call = call.filter(|c| c.pick.get() == Some(Choice::Deny));
        Some(call.map(|c| &mut c.words))
    }

    /// Put pasted `text` in the words for a Deny. Whether the box took or dropped it.
    pub(super) fn ask_paste(&mut self, text: &str, now: Instant) -> bool {
        self.ask_stray(now);
        let open = self.ask.as_ref().and_then(Ask::call);
        let open = open.is_some_and(|c| c.sent.is_none());
        let Some(words) = self.ask_words() else {
            return false;
        };
        if words.is_none() && open {
            self.ask_hint(HOW_TO_PASTE, now);
            return true;
        }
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
                (true, _) => " allowed, it runs",
                (false, Some(_)) => " denied, with your words",
                (false, None) => " denied",
            };
            (ok, what.to_owned())
        }
        Outcome::Late if earlier => (no, ": answered already, maybe by you".into()),
        Outcome::Late => (no, ": answered already, yours not used".into()),
        Outcome::Gone if earlier => (no, ": waits no more, maybe by you".into()),
        Outcome::Gone => (no, ": waits no more, yours not used".into()),
        Outcome::NoHook => (bad, ": not taken, answer it there".into()),
        Outcome::Moving => (bad, ": not taken, it is moving".into()),
        Outcome::Unsupported => (no, format!(": answer it there, not from {machine}")),
        Outcome::NotWhole => (no, ": can't be allowed from here".into()),
        Outcome::Offline => (bad, format!(": not sent, {machine} is away")),
        Outcome::NotSent(why) => (bad, format!(": not sent, {}", plain(why))),
        Outcome::Unsure => (no, ": sent, not confirmed, look there".into()),
    };
    Said {
        mark,
        name: name.to_owned(),
        text,
        well: *outcome == Outcome::Taken,
    }
}
