//! Where a project stands, in the two lines a model wrote for it: what they show as, and whether
//! they still hold. They are read and nothing else: no key acts on them.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::home::{clip, ends, first_sentence, Has, Key};
use super::sends::{Note, Way};
use super::{as_of, App};
use crate::fleet::proto::ProjectSummary;
use crate::fleet::server::assistant::summary::no_denial;
use crate::fleet::view::model::{pad, plain};
use crate::fleet::view::ui::GREY;

/// Lines that no longer hold are shown, dated, for this long.
const OLD_MS: u64 = 24 * 3_600_000;
/// Lines that do hold are dated from here on.
const DATED_MS: u64 = 3 * 3_600_000;

/// What was written about a project.
pub(super) struct Standing {
    pub overall: String,
    pub moving: Option<String>,
    /// `as of 13:40`, where it is stale or not of the last hours. It is grey then.
    pub dated: Option<String>,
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
    /// server says when something changed; what the owner answered here, a decision filed since
    /// or a flag raised since does too. With nothing left to decide, what is stale says less than
    /// the facts.
    pub(super) fn standing_of(&self, key: &Key, h: &Has, now_ms: u64) -> Option<Standing> {
        let row = h.row?;
        // It was written before a decision came, or by a server that lets it say so: what stands
        // under it says otherwise. One written before a flag came is dated below.
        let said = no_denial(
            ProjectSummary {
                overall: row.overall.clone(),
                moving: row.moving.clone(),
            },
            !h.decisions.is_empty(),
        );
        let overall = plain(said.overall.as_deref()?);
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
        let here = |n: &Note| (&n.item.profile, &n.item.project) == (&key.0, &key.1);
        let answered = answered || self.assistant.notes.iter().any(|n| here(n) && n.at > at);
        let raised = h.todos.iter().filter_map(|s| s.info.needs_you.as_ref());
        let filed = h.decisions.iter().any(|i| i.created_at > at)
            || raised.into_iter().any(|f| f.since > at);
        let stale = row.summary_stale || answered || filed;
        let age = now_ms.saturating_sub(at);
        if stale && (age > OLD_MS || (h.decisions.is_empty() && h.todos.is_empty())) {
            return None;
        }
        Some(Standing {
            overall,
            moving: said.moving.as_deref().map(plain).filter(|m| !m.is_empty()),
            dated: (stale || age > DATED_MS).then(|| as_of(at, now_ms)),
        })
    }
}

impl Standing {
    /// The sentence under the project's line on the first screen.
    pub fn home_line(&self, width: usize) -> Line<'static> {
        let room = width.saturating_sub(4);
        let Some(when) = &self.dated else {
            return Line::raw(format!("    {}", fit(&self.overall, room)));
        };
        let text = fit(&self.overall, room.saturating_sub(when.chars().count() + 2));
        Line::styled(format!("    {when}  {text}"), Style::new().fg(GREY))
    }

    /// Its first sentence alone, for a narrow screen.
    pub fn short_line(&self, width: usize) -> Line<'static> {
        let first = first_sentence(&self.overall).0;
        Line::raw(format!("    {}", clip(&first, width.saturating_sub(4))))
    }

    /// The first `keep` of the two lines at the top of the project's page, one line each.
    pub fn page_lines(&self, width: usize, keep: usize) -> Vec<Line<'static>> {
        let grey = Style::new().fg(GREY);
        let room = width.saturating_sub(11).max(8);
        let label = |l: &str| Span::styled(format!(" {}", pad(l, 10)), grey);
        let overall = match &self.dated {
            None => Line::from(vec![label("Overall"), Span::raw(fit(&self.overall, room))]),
            Some(when) => {
                let text = fit(&self.overall, room.saturating_sub(when.chars().count() + 2));
                let left = vec![label("Overall"), Span::styled(text, grey)];
                ends(left, vec![Span::styled(when.clone(), grey)], width)
            }
        };
        let moving = self.moving.as_ref();
        let moving =
            moving.map(|m| Line::from(vec![label("Moving"), Span::styled(fit(m, room), grey)]));
        [Some(overall), moving]
            .into_iter()
            .flatten()
            .take(keep)
            .collect()
    }
}
