//! What exactly the owner is to do, where a decision wants something done or asks whether it is: the
//! lines the judge quoted, with what leads them in and where they stand, above the answers. The card
//! has each passage as written. Without steps the row says that none were found and where they may
//! be: "Done" is never offered for a job that the decision doesn't show.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use unicode_width::UnicodeWidthStr;

use super::asks::cut_cols;
use super::block::Frame;
use super::brief::Brief;
use super::rich::{segments, CardLines, CardLink, Linker, Word};
use super::{AItem, App};
use crate::fleet::ask::Missing;
use crate::fleet::claude::passage;
use crate::fleet::proto::{ItemBrief, TodoAlso, TodoLine, TodoPassage};
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{AMBER, GREY};

/// The most steps on the page. None is cut: what is left out may be what it must not be.
const STEPS: usize = 4;
/// The most other places on the page.
pub(super) const PLACES: usize = 4;

/// Whether `answer` says that something was done.
fn says_done(answer: &str) -> bool {
    let a = answer.trim().to_lowercase().replace('’', "'");
    let opens = |w: &&str| {
        a.strip_prefix(*w)
            .is_some_and(|r| !r.starts_with(char::is_alphanumeric))
    };
    [
        "done",
        "it's done",
        "all done",
        "i did",
        "i've done",
        "yes, done",
        "yes, it's done",
    ]
    .iter()
    .any(opens)
}

/// What the row of a decision says.
pub(super) enum Says {
    Steps,
    /// None was found, which is not to say that there are none.
    NotFound,
    /// Nothing that knows steps read it: only that they are not here.
    Unknown,
}

/// Something said of the steps, kept on one line: `text`, then a name that may open.
pub(super) struct Piece {
    before: String,
    pub name: String,
    /// Where the name opens.
    pub link: Option<String>,
    after: String,
    style: Style,
    /// What is between it and the one before.
    gap: &'static str,
}

impl Piece {
    pub fn say(before: impl Into<String>, style: Style) -> Piece {
        Piece {
            before: before.into(),
            name: String::new(),
            link: None,
            after: String::new(),
            style,
            gap: " · ",
        }
    }

    /// One of the other places.
    fn place(a: &TodoAlso, full: bool) -> Piece {
        let has = |w: &str| a.why.iter().any(|y| y == w);
        let unread = has(TodoAlso::UNREAD);
        let mut p = Piece::say(if unread { "couldn't read " } else { "" }, grey());
        p.name.clone_from(&a.label);
        if let Some(at) = a.at {
            p.name = format!("{}, {}", a.label, super::clock(at));
        }
        p.link.clone_from(&a.link);
        let said = [
            (TodoAlso::SKIPPED, "not looked at"),
            (TodoAlso::CUT, "cut"),
            (TodoAlso::SECTION, "one section read"),
            (TodoAlso::COMMENTS, "more comments"),
            (TodoAlso::STRANGER, "others' words not read"),
        ];
        let said = said.iter().filter(|(w, _)| has(w)).map(|(_, t)| *t);
        let said: Vec<&str> = said.take(if full { 4 } else { 1 }).collect();
        if !said.is_empty() {
            p.after = format!(" ({})", said.join(", "));
        }
        p
    }
}

fn grey() -> Style {
    Style::new().fg(GREY)
}

/// What is said of the steps besides themselves: that none were found, that the card has more of
/// what is around them (`hidden`), and where else some may be. `full`: on the card.
pub(super) fn besides(
    says: &Says,
    b: Option<&ItemBrief>,
    hidden: Option<String>,
    full: bool,
) -> Vec<Piece> {
    let amber = Style::new().fg(AMBER);
    let mut out = Vec::new();
    match says {
        Says::Steps => {}
        Says::NotFound => out.push(Piece::say("I found no steps", amber)),
        Says::Unknown => out.push(Piece::say("the steps are not listed here", amber)),
    }
    out.extend(hidden.map(|h| Piece::say(h, grey())));
    let also = b.map_or(&[][..], |b| &b.also);
    let most = if full { usize::MAX } else { PLACES };
    for (n, a) in also.iter().take(most).enumerate() {
        let mut p = Piece::place(a, full);
        if n == 0 {
            p.before.insert_str(0, "Also see: ");
        }
        out.push(p);
    }
    let more: u32 = also.iter().skip(most).map(|a| a.more.max(1)).sum();
    if more > 0 {
        out.push(Piece::say(format!("+{more}"), grey()));
    }
    out
}

/// `text`, a piece of code, for what joins words at one space and opens links: [`as_written`] has it back
/// as it is.
pub(super) fn as_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' => out.push(OPEN),
            c if c.is_whitespace() => match chars.peek() {
                Some(c) if c.is_whitespace() => out.push(SPACE),
                _ => out.push(' '),
            },
            c => out.push(c),
        }
    }
    out
}

/// `text` with what stands between backticks [`as_code`].
pub(super) fn coded(text: &str) -> String {
    in_code(text, as_code)
}

/// `text`, a line of code, [`as_code`] and with no path in it.
pub(super) fn command(text: &str) -> String {
    as_code(text).replace('/', &SLASH.to_string())
}

/// `text` with no path in the commands that stand between backticks.
pub(super) fn commands(text: &str) -> String {
    in_code(text, |code| {
        match code.trim().contains(char::is_whitespace) {
            true => code.replace('/', &SLASH.to_string()),
            false => code.to_owned(),
        }
    })
}

/// `text` with `of` what stands between backticks.
fn in_code(text: &str, of: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('`') {
        let (before, code) = rest.split_at(at);
        out.push_str(before);
        let marks = code.len() - code.trim_start_matches('`').len();
        let (mark, inner) = code.split_at(marks);
        out.push_str(mark);
        // It ends at as many again.
        let runs = inner.match_indices(mark);
        let end = runs.map(|(n, _)| n).find(|n| {
            let after = &inner[n + marks..];
            !after.starts_with('`') && !inner[..*n].ends_with('`')
        });
        rest = match end {
            Some(end) => {
                out.push_str(&of(&inner[..end]));
                out.push_str(mark);
                &inner[end + marks..]
            }
            None => inner,
        };
    }
    out.push_str(rest);
    out
}

/// What [`as_code`] was given.
pub(super) fn as_written(text: &str) -> String {
    let text = text.replace(SPACE, " ").replace(OPEN, "[");
    text.replace(SLASH, "/")
}

/// Whether [`as_written`] changes `text`.
pub(super) fn is_coded(text: &str) -> bool {
    text.contains([SPACE, OPEN, SLASH])
}

// Characters of no script: a space of code that stays beside another, its bracket, which opens no link, and
// the slash of a command, which names no file.
const SPACE: char = '\u{e002}';
const OPEN: char = '\u{e003}';
const SLASH: char = '\u{e004}';

/// `text` without its markdown, as the rest of the view shows it: no marks of a heading, of emphasis or
/// of code ([`passage::plain`]). Its links stay, to be opened, and so does what is struck out.
pub(super) fn plain(text: &str) -> String {
    // Characters of no script stand for those meanwhile.
    const STRUCK: &str = "\u{e000}";
    const LINK: &str = "\u{e001}";
    let body = text.trim();
    let rest = body.trim_start_matches('#');
    let head = rest.len() < body.len() && (rest.is_empty() || rest.starts_with(' '));
    let body = &coded(if head { rest.trim_start() } else { body });
    if [STRUCK, LINK].iter().any(|c| body.contains(c)) {
        return body.to_owned();
    }
    let mut links = Vec::new();
    let parts = segments(body).into_iter().map(|(text, to)| match to {
        Some(to) => {
            links.push(format!("[{text}]({to})"));
            LINK.to_owned()
        }
        None => text.replace("~~", STRUCK),
    });
    let read = passage::plain(&parts.collect::<String>()).replace(STRUCK, "~~");
    let mut links = links.into_iter();
    let mut out = String::new();
    for (n, part) in read.split(LINK).enumerate() {
        if n > 0 {
            out.push_str(&links.next().unwrap_or_default());
        }
        out.push_str(part);
    }
    out
}

/// `text`, of the line `l`, as it is read: code keeps its characters, and only a step has its mark.
pub(super) fn read(l: &TodoLine, text: &str) -> String {
    let text = match l.code {
        true => as_code(text),
        false => plain(text),
    };
    match !is_step(l) && text.trim_start().starts_with('▸') {
        true => text.trim_start_matches(['▸', ' ']).to_owned(),
        false => text,
    }
}

/// Whether `l` is a step, also one that the list has no room for.
pub(super) fn is_step(l: &TodoLine) -> bool {
    l.step.is_some() || l.extra
}

/// `text` without the dash of a list's item: beside the steps only a step looks like one.
pub(super) fn undashed(text: &str) -> &str {
    let mut dashes = ["- ", "* ", "+ "].iter();
    dashes.find_map(|m| text.strip_prefix(m)).unwrap_or(text)
}

/// The line `l` of a passage says what the step `text` does already ("Never do these: ...").
pub(super) fn said_in(l: &TodoLine, text: &str) -> bool {
    let said = l.text.replace(['*', '#'], "");
    text.starts_with(said.trim().trim_end_matches([':', '.']))
}

/// What is right before the step that `is`, or after it, in `p`, where that is no step: the line, or
/// the places of those that aren't here; and the place it is told once by.
pub(super) fn beside(
    p: &TodoPassage,
    is: impl Fn(&TodoLine) -> bool,
    before: bool,
) -> Option<(Result<&TodoLine, std::ops::Range<u32>>, u32)> {
    let at = match before {
        true => p.lines.iter().position(is)?,
        false => p.lines.iter().rposition(is)?,
    };
    // A picture has no words: what is behind it counts.
    let mut at = at;
    let next = loop {
        let n = p.lines[at].n;
        let next = match before {
            true => at.checked_sub(1),
            false => Some(at + 1).filter(|at| *at < p.lines.len()),
        };
        let l = next.map(|at| &p.lines[at]);
        let gone = match before {
            true => l.map_or(1, |l| l.n + 1)..n,
            false => n + 1..l.map_or(p.of + 1, |l| l.n),
        };
        if !gone.is_empty() {
            let first = gone.start;
            return Some((Err(gone), first));
        }
        match (next, l) {
            (Some(next), Some(l)) if !l.code && passage::wordless(&l.text) => at = next,
            _ => break l,
        }
    };
    let l = next.filter(|l| l.step.is_none() && !l.extra)?;
    Some((Ok(l), l.n))
}

/// That `n` lines aren't here, where they stand.
pub(super) fn left_out(n: u32, width: usize) -> String {
    let s = if n == 1 { "" } else { "s" };
    cut_cols(&format!("… {n} line{s} left out here"), width)
}

/// The words of `l`: code has no markdown.
fn words(l: &TodoLine, text: &str, linker: Linker) -> Vec<Word> {
    match l.code {
        true => linker.as_written(text),
        false => linker.words(text),
    }
}

/// Where a step or a passage stands: what it names, or which message, with its time where that is known
/// (none for the one that asks).
pub(super) fn stands(from: &str, link: Option<&str>, at: Option<u64>) -> String {
    let from = match (link, from) {
        (Some(_), from) if !from.is_empty() => return from.to_owned(),
        (_, "" | "message") if at.is_some() => "another message",
        (_, "" | "message") => "its message",
        (_, from) => from,
    };
    match at {
        Some(at) => format!("{from}, {}", super::clock(at)),
        None => from.to_owned(),
    }
}

impl App {
    fn todo_says(&self, i: &AItem, b: &Brief, answers: &[String]) -> Option<Says> {
        let sent = super::SENT_KINDS.contains(&i.kind.as_str());
        let jb = i.brief.as_deref();
        if sent || i.stall == "permission" {
            return None;
        }
        if jb.is_some_and(|j| !j.todo.is_empty()) {
            return Some(Says::Steps);
        }
        let owes = i.ask.as_ref();
        let owes = owes.is_some_and(|a| a.missing.contains(&Missing::Steps));
        if owes || jb.is_some_and(|j| j.job == Some(true)) {
            return Some(Says::NotFound);
        }
        let parts = b.parts.iter().flat_map(|p| &p.options);
        let done = answers.iter().chain(parts).any(|a| says_done(a));
        done.then_some(Says::Unknown)
    }

    /// The row of what there is to do; `answers`: those offered.
    pub(super) fn todo_row(
        &self,
        out: &mut CardLines,
        i: &AItem,
        b: &Brief,
        answers: &[String],
        linker: Linker,
        f: &Frame,
    ) {
        let grey = grey();
        let Some(says) = self.todo_says(i, b, answers) else {
            return;
        };
        let mut head = Some("Steps");
        let mut lead = |mark: &'static str| {
            let l = pad(head.take().unwrap_or_default(), f.text - f.indent);
            let l = Span::styled(format!("{}{l}", " ".repeat(f.indent)), grey);
            vec![l, Span::styled(mark, grey)]
        };
        let text_w = f.edge.saturating_sub(f.text).max(8);
        let steps = i.brief.as_deref().map_or(&[][..], |j| &j.todo);
        let passages = i.brief.as_deref().map_or(&[][..], |j| &j.passages);
        let most = if f.full { usize::MAX } else { STEPS };
        // One more is shown rather than counted.
        let most = if steps.len() == most.saturating_add(1) {
            steps.len()
        } else {
            most
        };
        let urls = self.look_urls(i);
        let opens = |link: &str| {
            let at = i.looks.iter().position(|l| l.target == link)?;
            urls.get(at)?.clone()
        };
        if f.full && !passages.is_empty() {
            for p in passages {
                passage(out, p, &mut lead, &opens, linker, f);
            }
            let pieces = besides(&says, i.brief.as_deref(), None, true);
            put(out, pieces, lead, opens, f);
            return;
        }
        let place = |n: usize| {
            let s = &steps[n];
            let is = |l: &TodoLine| l.step == Some(n as u32);
            let p = passages.iter().find(|p| p.lines.iter().any(is));
            stands(&s.from, s.link.as_deref(), p.and_then(|p| p.at))
        };
        // Steps that the list has no room for.
        let lines = passages.iter().flat_map(|p| &p.lines);
        let extra = lines.filter(|l| l.extra).count();
        // What a step's passage says over it, once.
        let mut shown = Vec::new();
        // The lines that are said not to be here.
        let mut told = Vec::new();
        for (n, s) in steps.iter().enumerate().take(most) {
            let is = |l: &TodoLine| l.step == Some(n as u32);
            for (k, p) in passages.iter().enumerate() {
                let Some(at) = p.lines.iter().position(is) else {
                    continue;
                };
                for l in p.lines[..at].iter().filter(|l| l.over) {
                    if !shown.contains(&(k, l.n)) && l.step.is_none() && !said_in(l, &s.text) {
                        let next = vec![Span::raw(" ".repeat(f.text))];
                        let said = words(l, &read(l, &l.text), linker);
                        out.wrapped_words(lead(""), next, &said, text_w, None, grey);
                    }
                    shown.push((k, l.n));
                }
                shown.extend(p.lines.iter().filter(|l| is(l)).map(|l| (k, l.n)));
            }
            // What is right beside a step may turn it around: before it, and under where it stands.
            let mut beside = |out: &mut CardLines, before: bool, lead: Option<Vec<_>>| {
                let mut lead = lead;
                for (k, p) in passages.iter().enumerate() {
                    let Some((said, l)) = beside(p, is, before) else {
                        continue;
                    };
                    if shown.contains(&(k, l)) || told.contains(&(k, l)) {
                        continue;
                    }
                    let next = vec![Span::raw(" ".repeat(f.text))];
                    let first = lead.take().unwrap_or_else(|| next.clone());
                    match said {
                        Ok(l) => {
                            // Another item has no dash here: each with one is a step.
                            let said = words(l, &read(l, undashed(&l.text)), linker);
                            out.wrapped_words(first, next, &said, text_w, None, grey);
                            shown.push((k, l.n));
                        }
                        Err(gone) => {
                            let mut l = first;
                            l.push(Span::styled(left_out(gone.len() as u32, text_w), grey));
                            out.push(Line::from(l));
                            told.extend(gone.map(|n| (k, n)));
                        }
                    }
                }
                lead
            };
            let at = lead("");
            let first = match beside(out, true, Some(at)) {
                Some(mut unused) => {
                    unused.truncate(1);
                    unused.push(Span::styled("- ", grey));
                    unused
                }
                None => lead("- "),
            };
            let next = vec![Span::raw(" ".repeat(f.text + 2))];
            // A step has no markdown left: what looks like it is what it says.
            let said = linker.as_written(&s.text);
            out.wrapped_words(first, next, &said, text_w - 2, None, Style::new());
            // Where it stands, once after the last of those from the same.
            if n + 1 < most.min(steps.len()) && place(n + 1) == place(n) {
                beside(out, false, None);
                continue;
            }
            let named = s.link.as_deref().filter(|_| !s.from.is_empty());
            let from = cut_cols(&place(n), text_w / 2);
            let left = steps.len().saturating_sub(n + 1) + extra;
            let rest =
                (n + 1 == most.min(steps.len()) && left > 0).then(|| format!(" · +{left} more"));
            let rest = rest.unwrap_or_default();
            let used = out.lines.last().map_or(0, Line::width);
            let wide = 2 + from.width() + rest.width();
            if used + wide > f.edge {
                out.push(Line::from(Span::raw(" ".repeat(f.text))));
            }
            let line = out.lines.len() - 1;
            let l = &mut out.lines[line];
            l.spans.push(Span::raw("  "));
            let col = l.width();
            let url = named.and_then(opens);
            let style = match &url {
                Some(_) => grey.add_modifier(Modifier::UNDERLINED),
                None => grey,
            };
            l.spans.push(Span::styled(from.clone(), style));
            l.spans.push(Span::styled(rest, grey));
            if let Some(url) = url {
                let (text, fg, bold) = (from, style.fg, false);
                out.links.push(CardLink {
                    line,
                    col,
                    text,
                    url,
                    fg,
                    bold,
                });
            }
            beside(out, false, None);
        }
        shown.sort_unstable();
        shown.dedup();
        // All there is, what is around the passages too: it may say that none of it is to be done.
        let of = passages.iter().map(|p| (p.of + p.rest) as usize);
        let of: usize = of.sum();
        let has: usize = passages.iter().map(|p| p.lines.len()).sum();
        let hidden = (of > shown.len()).then(|| match of > has {
            true => format!("→ {has} of {of} lines as written"),
            false => format!("→ all {of} lines as written"),
        });
        let asked = !matches!(says, Says::Steps) && !f.full && hidden.is_none();
        let mut pieces = besides(&says, i.brief.as_deref(), hidden, f.full);
        pieces.extend(asked.then(|| Piece::say("→ has what it asked", grey)));
        put(out, pieces, lead, opens, f);
    }
}

/// The passage `p` as written: its steps marked, the rest dimmed, and what is left out of it told.
fn passage(
    out: &mut CardLines,
    p: &TodoPassage,
    lead: &mut impl FnMut(&'static str) -> Vec<Span<'static>>,
    opens: &impl Fn(&str) -> Option<String>,
    linker: Linker,
    f: &Frame,
) {
    let text_w = f.edge.saturating_sub(f.text).max(8);
    let mut from = Piece::say("", grey());
    from.name = stands(&p.from, p.link.as_deref(), p.at);
    from.link.clone_from(&p.link);
    put(out, vec![from], &mut *lead, opens, f);
    let mut left = |out: &mut CardLines, n: u32| {
        if n > 0 {
            let mut l = lead("");
            l.push(Span::styled(left_out(n, text_w), grey()));
            out.push(Line::from(l));
        }
    };
    let mut at = 0;
    for l in &p.lines {
        left(out, l.n.saturating_sub(at + 1));
        at = l.n;
        let deep = (l.deep as usize).min(8).min(text_w / 4);
        let pad = " ".repeat(f.text + deep);
        let (mark, style) = match is_step(l) {
            true => ("▸ ", Style::new()),
            false => ("  ", grey()),
        };
        let first = vec![Span::raw(pad.clone()), Span::styled(mark, grey())];
        let next = vec![Span::raw(format!("{pad}  "))];
        let said = words(l, &read(l, &l.text), linker);
        out.wrapped_words(first, next, &said, text_w - 2 - deep, None, style);
    }
    left(out, p.of.saturating_sub(at));
    if p.rest > 0 {
        let s = if p.rest == 1 { "" } else { "s" };
        let said = format!("+{} line{s} around this, not shown", p.rest);
        let mut l = lead("");
        l.push(Span::styled(cut_cols(&said, text_w), grey()));
        out.push(Line::from(l));
    }
}

/// The pieces of [`besides`], as many to a line as there is room for.
pub(super) fn put(
    out: &mut CardLines,
    pieces: Vec<Piece>,
    mut lead: impl FnMut(&'static str) -> Vec<Span<'static>>,
    opens: impl Fn(&str) -> Option<String>,
    f: &Frame,
) {
    let text_w = f.edge.saturating_sub(f.text).max(8);
    for (n, p) in pieces.into_iter().enumerate() {
        let most = text_w - usize::from(!p.name.is_empty());
        let before = cut_cols(&p.before, most);
        let left = text_w - before.width();
        // The least of a name that says which.
        let after = if p.after.width() + 8 <= left {
            p.after
        } else {
            String::new()
        };
        let name = match p.name.is_empty() {
            true => String::new(),
            false => cut_cols(&p.name, left - after.width()),
        };
        let wide = before.width() + name.width() + after.width();
        let used = out.lines.last().map_or(0, Line::width);
        if n == 0 || used + p.gap.width() + wide > f.edge {
            out.push(Line::from(lead("")));
        } else if let Some(l) = out.lines.last_mut() {
            l.spans.push(Span::styled(p.gap, Style::new().fg(GREY)));
        }
        let line = out.lines.len() - 1;
        let l = &mut out.lines[line];
        l.spans.push(Span::styled(before, p.style));
        let col = l.width();
        let url = p.link.as_deref().and_then(&opens);
        let style = match &url {
            Some(_) => p.style.add_modifier(Modifier::UNDERLINED),
            None => p.style,
        };
        l.spans.push(Span::styled(name.clone(), style));
        l.spans.push(Span::styled(after, p.style));
        if let Some(url) = url {
            let (text, fg, bold) = (name, style.fg, false);
            out.links.push(CardLink {
                line,
                col,
                text,
                url,
                fg,
                bold,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_marks_around_words_go() {
        for (text, want) in [
            ("### Under **Policy**:", "Under Policy:"),
            ("Press **Save** in `Policy`.", "Press Save in Policy."),
            ("**Set `a**b` to on**.", "Set a**b to on."),
            ("(**now**), \"**then**\"", "(now), \"then\""),
            ("`*.js`", "*.js"),
        ] {
            assert_eq!(super::plain(text), want);
        }
        for text in [
            "*.example.com",
            "dist/*.js",
            "**/*.js and **/*.ts",
            "**/build/**",
            "src/** or lib/**",
            "__init__",
            "list[0] to 5*3",
            "2**8 and 2**16",
            "2 ** 8 ** 2",
            "a ` alone",
            "**not closed",
            "#52 first",
            "****",
        ] {
            assert_eq!(super::plain(text), text);
        }
    }

    #[test]
    fn an_answer_that_says_done_is_known() {
        for a in [
            "Done",
            "Done, the form is updated",
            "It’s done",
            "I did it",
            "done",
        ] {
            assert!(super::says_done(a), "{a}");
        }
        for a in ["Later", "Not done yet", "Donera", "I didn't"] {
            assert!(!super::says_done(a), "{a}");
        }
    }
}
