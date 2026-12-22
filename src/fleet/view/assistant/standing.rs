//! Where a project stands, in the two lines a model wrote for it: what they show as, and whether
//! they still hold. They are read and nothing else: no key acts on them.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::home::{clip, first_sentence, Has, Key};
use super::sends::Way;
use super::{clock, one_line, App};
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::GREY;

/// Lines that no longer hold are shown, dated, for this long.
const OLD_MS: u64 = 24 * 3_600_000;

/// What was written about a project.
pub(super) struct Standing {
    pub overall: String,
    pub moving: Option<String>,
    /// When it was written (Unix ms), where something changed since.
    pub old: Option<u64>,
}

fn plain(text: &str) -> String {
    let shown: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    one_line(&shown)
}

/// `text` in at most `max` characters: whole, or its sentences that fit, or cut at a word.
fn fit(text: &str, max: usize) -> String {
    let (mut out, mut rest) = (String::new(), text);
    while !rest.is_empty() {
        let (next, _) = first_sentence(rest);
        let longer = [out.as_str(), next.as_str()].join(" ");
        if longer.trim_start().chars().count() > max {
            break;
        }
        out = longer.trim_start().to_owned();
        rest = rest[next.len()..].trim_start();
    }
    if out.is_empty() {
        clip(text, max)
    } else {
        out
    }
}

impl App {
    /// Where the project `key` stands, when that was written and is not too old to say. The
    /// server says when something changed; what the owner answered here, or a decision filed
    /// since, does too.
    pub(super) fn standing_of(&self, key: &Key, h: &Has, now_ms: u64) -> Option<Standing> {
        let row = h.row?;
        let overall = plain(row.overall.as_deref()?);
        let at = row.summary_at?;
        if overall.is_empty() {
            return None;
        }
        let answered = self.assistant.answered.iter().any(|a| {
            (&a.item.profile, &a.item.project) == (&key.0, &key.1)
                && match a.way {
                    Way::Sent { at: sent, .. } => sent > at,
                    _ => true,
                }
        });
        let filed = h.decisions.iter().any(|i| i.created_at > at);
        let old = row.summary_stale || answered || filed;
        if old && now_ms.saturating_sub(at) > OLD_MS {
            return None;
        }
        Some(Standing {
            overall,
            moving: row.moving.as_deref().map(plain).filter(|m| !m.is_empty()),
            old: old.then_some(at),
        })
    }
}

impl Standing {
    /// The sentence under the project's line on the first screen.
    pub fn home_line(&self, width: usize) -> Line<'static> {
        let grey = Style::new().fg(GREY);
        let room = width.saturating_sub(4);
        match self.old {
            None => Line::raw(format!("    {}", fit(&self.overall, room))),
            Some(at) => {
                let when = format!("At {}  ", clock(at));
                let text = fit(&self.overall, room.saturating_sub(when.len()));
                Line::styled(format!("    {when}{text}"), grey)
            }
        }
    }

    /// Both lines at the top of the project's page, wrapped.
    pub fn page_lines(&self, width: usize) -> Vec<Line<'static>> {
        let grey = Style::new().fg(GREY);
        let label = match self.old {
            None => "Overall".to_owned(),
            Some(at) => format!("At {}", clock(at)),
        };
        let first = if self.old.is_some() {
            grey
        } else {
            Style::new()
        };
        let mut out = Vec::new();
        let said = [Some((label, &self.overall, first)), {
            let moving = self.moving.as_ref();
            moving.map(|m| ("Moving".to_owned(), m, grey))
        }];
        for (label, text, style) in said.into_iter().flatten() {
            for (n, l) in super::wrap(text, width.saturating_sub(11).max(8))
                .into_iter()
                .enumerate()
            {
                let label = if n == 0 { label.as_str() } else { "" };
                out.push(Line::from(vec![
                    Span::styled(format!(" {}", pad(label, 10)), grey),
                    Span::styled(l, style),
                ]));
            }
        }
        out
    }
}
