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
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{AMBER, GREY};

/// The most steps on the page. None is cut: what is left out may be what it must not be.
const STEPS: usize = 4;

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
enum Says {
    Steps,
    /// The session, and what it names, don't say them.
    Unsaid,
    /// Nothing that knows steps read it: only that they are not here.
    Unknown,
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
            return Some(Says::Unsaid);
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
        let more = if f.full {
            ""
        } else {
            " · → has what it asked"
        };
        let unread = i.brief.as_deref().map_or(&[][..], |j| &j.todo_unread);
        let text = match says {
            Says::Steps => String::new(),
            Says::Unsaid if !unread.is_empty() => {
                format!(
                    "couldn't read {}{more}",
                    unread.join(", ").replace("issue ", "")
                )
            }
            Says::Unsaid => format!("it didn't say what to change{more}"),
            Says::Unknown => format!("the steps are not listed here{more}"),
        };
        if !text.is_empty() {
            let mut l = lead("");
            l.push(Span::styled(
                cut_cols(&text, text_w),
                Style::new().fg(AMBER),
            ));
            out.push(Line::from(l));
            return;
        }
        let steps = i.brief.as_deref().map_or(&[][..], |j| &j.todo);
        let most = if f.full { usize::MAX } else { STEPS };
        // One more is shown rather than counted.
        let most = if steps.len() == most.saturating_add(1) {
            steps.len()
        } else {
            most
        };
        let urls = self.look_urls(i);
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
            let at = named.and_then(|t| i.looks.iter().position(|l| l.target == t));
            let url = at.and_then(|n| urls.get(n)?.clone());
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
