//! What exactly the owner is to do, where a decision wants something done or asks whether it is:
//! each step with where it stands, above the answers. Without them the row says so: "Done" is never
//! offered for a job that the decision doesn't show.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use unicode_width::UnicodeWidthStr;

use super::asks::cut_cols;
use super::block::Frame;
use super::brief::Brief;
use super::rich::{CardLines, CardLink, Linker};
use super::{AItem, App};
use crate::fleet::ask::Missing;
use crate::fleet::proto::{ItemBrief, TodoMore};
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{AMBER, GREY};

/// The most steps on the page. None is cut: what is left out may be what it must not be.
pub(super) const STEPS: usize = 4;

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
    /// The session, and what it names, don't say them: only where that is known.
    Unsaid,
    /// None was found, which is not to say that there are none.
    NotFound,
    /// Nothing that knows steps read it: only that they are not here.
    Unknown,
}

/// Something said of the steps, kept on one line: `text`, then a name that may open.
pub(super) struct Piece {
    before: String,
    name: String,
    /// Where the name opens.
    link: Option<String>,
    after: &'static str,
    style: Style,
    /// What is between it and the one before.
    gap: &'static str,
}

impl Piece {
    pub(super) fn say(before: impl Into<String>, style: Style) -> Piece {
        Piece {
            before: before.into(),
            name: String::new(),
            link: None,
            after: "",
            style,
            gap: " · ",
        }
    }

    fn of(mut self, m: &TodoMore) -> Piece {
        self.link = m.link.clone();
        self.name = match m.link {
            Some(_) => m.from.clone(),
            None => "its message".into(),
        };
        self
    }
}

/// What is said of the steps besides themselves: that there are none, where others are, and what
/// couldn't be read. `full`: on the card, which has what was asked.
pub(super) fn besides(says: &Says, b: Option<&ItemBrief>, full: bool) -> Vec<Piece> {
    let (amber, grey) = (Style::new().fg(AMBER), Style::new().fg(GREY));
    let mut out = Vec::new();
    match says {
        Says::Steps => {}
        Says::Unsaid => out.push(Piece::say("it didn't say what to change", amber)),
        Says::NotFound => out.push(Piece::say("I found no steps", amber)),
        Says::Unknown => out.push(Piece::say("the steps are not listed here", amber)),
    }
    let none = !matches!(says, Says::Steps);
    let mut asked = none;
    let more = b.map_or(&[][..], |b| &b.todo_more);
    let (left, maybe): (Vec<_>, Vec<_>) = more.iter().partition(|m| m.left > 0);
    for m in left {
        let least = if m.maybe { "at least " } else { "" };
        out.push(Piece::say(format!("{least}{} more not shown: ", m.left), amber).of(m));
        asked |= m.link.is_none();
    }
    // With no steps its message is what `→` has.
    let maybe = maybe.into_iter().filter(|m| !none || m.link.is_some());
    let maybe: Vec<_> = maybe.collect();
    for (n, m) in maybe.iter().enumerate() {
        let before = if n == 0 && !none { "maybe more: " } else { "" };
        let mut p = Piece::say(before, grey).of(m);
        p.gap = if n == 0 { " · " } else { ", " };
        if none && n + 1 == maybe.len() {
            p.after = " may have them";
        }
        asked |= m.link.is_none();
        out.push(p);
    }
    let unread = b.map_or(&[][..], |b| &b.todo_unread);
    if !unread.is_empty() {
        let names = unread.join(", ").replace("issue ", "");
        out.push(Piece::say(format!("couldn't read {names}"), amber));
    }
    if asked && !full {
        out.push(Piece::say("→ has what it asked", grey));
    }
    out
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
        if jb.is_some_and(|j| j.todo_none) {
            return Some(Says::Unsaid);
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
        let grey = Style::new().fg(GREY);
        let Some(says) = self.todo_says(i, b, answers) else {
            return;
        };
        let mut head = Some("To do");
        let mut lead = |mark: &'static str| {
            let l = pad(head.take().unwrap_or_default(), f.text - f.indent);
            let l = Span::styled(format!("{}{l}", " ".repeat(f.indent)), grey);
            vec![l, Span::styled(mark, grey)]
        };
        let text_w = f.edge.saturating_sub(f.text).max(8);
        let steps = i.brief.as_deref().map_or(&[][..], |j| &j.todo);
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
        for (n, s) in steps.iter().enumerate().take(most) {
            let first = lead("- ");
            let next = vec![Span::raw(" ".repeat(f.text + 2))];
            out.wrapped(first, next, &s.text, linker, text_w - 2, None, Style::new());
            // Where it stands, once after the last of those from the same.
            if steps.get(n + 1).is_some_and(|s2| s2.from == s.from) && n + 1 < most {
                continue;
            }
            let named = s.link.as_deref().filter(|_| !s.from.is_empty());
            let from = named.map_or("its message", |_| s.from.as_str());
            let from = cut_cols(from, text_w / 2);
            let left = steps.len().saturating_sub(n + 1);
            let rest = (n + 1 == most && left > 0).then(|| format!(" · +{left} more"));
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
        }
        let pieces = besides(&says, i.brief.as_deref(), f.full);
        put(out, pieces, lead, opens, f);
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
            ""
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
