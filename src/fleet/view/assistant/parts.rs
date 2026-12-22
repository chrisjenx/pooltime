//! A decision that asks several things: one question after the other, each with its own answers
//! and its own suggestion, and one reply built from what is picked. A key answers the marked
//! question only; nothing goes before every question has an answer and `enter` is pressed.

use std::time::{Duration, Instant};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::brief::{built, confirm_built, guessed_in, Brief, Rec};
use super::rich::CardLines;
use super::{item_peek, wrap, AItem, App, Card, State};
use crate::fleet::proto::BriefPart;
use crate::fleet::view::app::Action;
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{GREY, LAVENDER};

/// The key that answered a question answers no other for this long: a second press meant for the
/// next one gets through. A pick is never sent by itself and `backspace` undoes it, so a key held
/// down may answer one more.
const SAME_KEY: Duration = Duration::from_millis(250);

/// What is picked so far of a decision's questions.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Picks {
    /// The questions as they were when the first was answered.
    of: Vec<BriefPart>,
    /// The option of each (`None`: not yet).
    pub picked: Vec<Option<usize>>,
    /// The marked question; the last one once all have an answer.
    pub at: usize,
    /// The key that answered last, and until when it is ignored ([`SAME_KEY`]).
    key: Option<(char, Instant)>,
    /// After a press that was ignored, every key that answers is until then: what was typed on
    /// was meant for the question the lost one would have led to.
    shut: Option<Instant>,
}

impl Picks {
    pub fn is_empty(&self) -> bool {
        self.picked.iter().all(Option::is_none)
    }

    /// How many questions have no answer yet.
    pub fn left(&self) -> usize {
        self.picked.iter().filter(|p| p.is_none()).count()
    }

    /// Whether every question has an answer.
    pub fn full(&self) -> bool {
        !self.picked.is_empty() && self.left() == 0
    }

    /// Whether nothing is asked any more: every question has an answer, and the owner went back
    /// to none of them.
    pub fn settled(&self) -> bool {
        self.full() && self.at + 1 == self.picked.len()
    }

    /// The same, with the mark on the last question: words that came back.
    pub fn done(mut self) -> Picks {
        self.at = self.picked.len().saturating_sub(1);
        self.key = None;
        self.shut = None;
        self
    }
}

/// Where the lines of [`part_lines`] go.
pub(super) struct Place {
    /// The column a question starts at, and the one its text does.
    pub indent: usize,
    pub text: usize,
    /// The right edge.
    pub edge: usize,
    /// Room for the long wording.
    pub wide: bool,
}

impl State {
    /// Whether the line holds the reply built from the picks, as it was built.
    pub(super) fn building(&self) -> bool {
        self.card
            .as_ref()
            .is_some_and(|c| !c.picks.is_empty() && c.agreed_on(&self.draft.text))
    }

    /// Give up what was picked.
    pub(super) fn drop_picks(&mut self) {
        if let Some(c) = self.card.as_mut() {
            c.picks = Picks::default();
        }
    }
}

impl App {
    /// The open decision when it asks several things.
    fn parts_open(&self) -> Option<(AItem, Brief)> {
        self.card_brief()
            .filter(|(_, b)| matches!(b.rec, Rec::Parts))
    }

    /// The question the keys answer now (from 0), and the open decision's brief.
    pub(super) fn part_marked(&self) -> Option<(usize, Brief)> {
        let (_, b) = self.parts_open()?;
        Some((self.assistant.card.as_ref()?.picks.at, b))
    }

    /// `tab`: the suggestion for the marked question. `None` when the decision asks one thing.
    pub(super) fn part_agree(&mut self, now: Instant) -> Option<Action> {
        let (at, b) = self.part_marked()?;
        let settled = |c: &Card| c.picks.settled();
        if self.assistant.card.as_ref().is_some_and(settled) {
            // All answered: `tab` never changes one that was picked.
            return Some(Action::None);
        }
        match b.parts.get(at).map(|p| p.pick) {
            Some(Some(n)) => self.part_answer(n, '\t', now),
            Some(None) => {
                self.set_status("no suggestion for this question: pick one", false, now);
                Some(Action::None)
            }
            None => Some(Action::None),
        }
    }

    /// Answer the marked question with option `n`, and mark the next without an answer.
    /// Nothing is sent and writing doesn't start: the reply so far shows on the line. `key`: what
    /// was pressed. `None` when there is no such option.
    pub(super) fn part_answer(&mut self, n: usize, key: char, now: Instant) -> Option<Action> {
        let (i, b) = self.parts_open()?;
        let st = &mut self.assistant;
        let own = !st.draft.is_empty() && !st.building();
        let card = st.card.as_mut()?;
        if own {
            self.set_status("esc again to clear first", false, now);
            return Some(Action::None);
        }
        if card.picks.of != b.parts {
            card.picks = Picks {
                picked: vec![None; b.parts.len()],
                of: b.parts.clone(),
                ..Picks::default()
            };
        }
        let p = &mut card.picks;
        let again = p.key.is_some_and(|(k, until)| k == key && now < until);
        if again || p.shut.is_some_and(|until| now < until) {
            // As long as the same key is: at any speed that loses one, what follows is lost too.
            p.shut = Some(now + SAME_KEY);
            let text = if p.settled() {
                "too fast, ignored: press again".to_owned()
            } else {
                format!("too fast, ignored: question {} is next", p.at + 1)
            };
            self.set_status(text, false, now);
            return Some(Action::None);
        }
        let part = b.parts.get(p.at)?;
        if n >= part.options.len() {
            return None;
        }
        p.picked[p.at] = Some(n);
        p.key = Some((key, now + SAME_KEY));
        p.shut = None;
        let open = |k: &usize| p.picked[*k].is_none();
        p.at = (p.at + 1..p.picked.len())
            .find(open)
            .or_else(|| (0..p.at).find(open))
            .unwrap_or(p.picked.len() - 1);
        let text = built(&b.parts, &p.picked);
        let risk = confirm_built(&i, item_peek(&i, card.peek.as_ref()), &b, &p.picked);
        card.agreed = Some(text.clone());
        card.agreed_confirm = risk;
        card.typing = false;
        st.draft.set(&text);
        // A hint about the question before is done with.
        if self.status.as_ref().is_some_and(|s| !s.error) {
            self.status = None;
        }
        self.part_in_sight();
        Some(Action::None)
    }

    /// `backspace`: the question before, with the picks as they are.
    pub(super) fn part_back(&mut self) {
        if self.parts_open().is_none() {
            return;
        }
        if let Some(c) = self.assistant.card.as_mut() {
            c.picks.at = c.picks.at.saturating_sub(1);
            c.picks.key = None;
            c.picks.shut = None;
        }
        self.part_in_sight();
    }

    /// Scroll the full card so the marked question shows (a page does it by itself).
    fn part_in_sight(&mut self) {
        if !self.assistant.card_open() {
            return;
        }
        let lines = self.assistant_card_lines(self.width as usize, self.wall_ms());
        // Without the rows that say there is more above and below.
        let rows = self.page.saturating_sub(1).max(1);
        if let (Some((from, end)), Some(c)) = (lines.keep, self.assistant.card.as_mut()) {
            if end > c.scroll + rows {
                c.scroll = end - rows;
            }
            c.scroll = c.scroll.min(from.max(end.saturating_sub(rows)));
        }
    }

    /// How many guesses of the assistant's the reply on the line has, unchanged as it is.
    pub(super) fn guesses_on_line(&self) -> usize {
        let st = &self.assistant;
        if let Some(c) = st.card.as_ref().filter(|_| st.building()) {
            return guessed_in(&c.picks.of, &c.picks.picked);
        }
        let guess = self
            .card_brief()
            .is_some_and(|(_, b)| b.guess && matches!(&b.rec, Rec::Say(r) if *r == st.draft.text));
        usize::from(guess)
    }

    /// Whether `enter` comes before every question has an answer; says which is left.
    pub(super) fn part_unfinished(&mut self, now: Instant) -> bool {
        let st = &self.assistant;
        let left = match &st.card {
            Some(c) if st.building() => c.picks.left(),
            _ => 0,
        };
        if left > 0 {
            let s = if left == 1 { "" } else { "s" };
            self.set_status(format!("{left} question{s} left to answer"), false, now);
        }
        left > 0
    }

    /// The keys that answer the marked question, for a footer: `tab agree`, `1-2 answer question
    /// 1`, `backspace previous question`.
    pub(super) fn part_keys(&self, wide: bool) -> Vec<String> {
        let Some((at, b)) = self.part_marked() else {
            return Vec::new();
        };
        let picks = self.assistant.card.as_ref().map(|c| &c.picks);
        let settled = picks.is_some_and(Picks::settled);
        let mut out = Vec::new();
        if let Some(p) = b.parts.get(at).filter(|_| !settled) {
            if p.pick.is_some() {
                out.push("tab agree".to_owned());
            }
            let n = p.options.len();
            out.push(if wide {
                format!("1-{n} answer question {}", at + 1)
            } else {
                format!("1-{n} pick")
            });
        }
        if at > 0 {
            out.push(if wide {
                "backspace previous question".into()
            } else {
                "backspace previous".into()
            });
        }
        out
    }

    /// How many answers the line has, when it is the reply built from all of them.
    pub(super) fn answers_on_line(&self) -> Option<usize> {
        let c = self.assistant.card.as_ref()?;
        (self.assistant.building() && c.picks.full()).then_some(c.picks.picked.len())
    }
}

/// `3 questions · 2 guesses`: what the owner meets on opening it, short.
pub(super) fn parts_hint(b: &Brief) -> String {
    let (some, guesses) = b.picks_of();
    let mut t = format!("{} questions", b.parts.len());
    match some - guesses {
        0 => {}
        n if n == b.parts.len() => t.push_str(" · answers ready"),
        n => t.push_str(&format!(" · {n} ready")),
    }
    match guesses {
        0 => {}
        1 => t.push_str(" · 1 guess"),
        n => t.push_str(&format!(" · {n} guesses")),
    }
    if some == 0 && b.look_first.is_some() {
        t.push_str(" · look first");
    }
    t
}

/// What the suggestions are on: `on 2 of the 3 questions; none on size: look at … first`.
fn summed_up(b: &Brief, wide: bool) -> String {
    let (some, guesses) = b.picks_of();
    let n = b.parts.len();
    let questions = if wide { " questions" } else { "" };
    let mut t = if some == 0 {
        "No suggestion".to_owned()
    } else if some == n && (guesses == 0 || guesses == n) {
        format!("on all {n}{questions}")
    } else if guesses == 0 || guesses == some {
        format!("on {some} of the {n}{questions}")
    } else {
        format!(
            "on {} of the {n}{questions}, my guess on {guesses}",
            some - guesses
        )
    };
    let without: Vec<usize> = (0..n).filter(|k| b.parts[*k].pick.is_none()).collect();
    if let ([one], true) = (without.as_slice(), some > 0) {
        let label = b.parts[*one].label.as_str();
        t.push_str(&if label.is_empty() {
            format!("; none on question {}", one + 1)
        } else {
            format!("; none on {}", super::brief::after_colon(label))
        });
    }
    if let Some(l) = &b.look_first {
        t.push_str(&if wide {
            format!(": look at {l} first")
        } else {
            ": look first".to_owned()
        });
    }
    t
}

/// The suggestions summed up, why, then each question with its answers under it. `look`: the key
/// that shows what to look at first, for the questions that wait for it. The lines of the marked
/// question.
pub(super) fn part_lines(
    out: &mut CardLines,
    b: &Brief,
    card: Option<&Card>,
    place: &Place,
    look: Vec<Span<'static>>,
    why: Option<String>,
) -> (usize, usize) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let grey = Style::new().fg(GREY);
    let lavender = Style::new().fg(LAVENDER);
    let label_w = place.text - place.indent;
    let text_w = place.edge.saturating_sub(place.text).max(8);
    let indent = || Span::raw(" ".repeat(place.text));
    let (some, guesses) = b.picks_of();
    let head = if some > 0 && guesses == some {
        "My guess"
    } else {
        "I'd say"
    };
    // With nothing to look at first, one key for all of them.
    let (look, right) = if b.look_first.is_some() || some > 0 {
        (look, Vec::new())
    } else {
        (Vec::new(), look)
    };
    let right_w: usize = right.iter().map(Span::width).sum();
    let room = text_w.saturating_sub(if right_w > 0 { right_w + 2 } else { 0 });
    let lines = wrap(&summed_up(b, place.wide), room.max(8));
    for (n, l) in lines.into_iter().enumerate() {
        let lead = if n == 0 {
            Span::styled(
                format!("{}{}", " ".repeat(place.indent), pad(head, label_w)),
                grey,
            )
        } else {
            indent()
        };
        let style = if some == 0 { grey } else { Style::new() };
        out.push(Line::from(vec![lead, Span::styled(l, style)]));
        if n == 0 && right_w > 0 {
            out.right_align(right.clone(), place.edge);
        }
    }
    for l in why.iter().flat_map(|w| wrap(w, text_w)) {
        out.push(Line::from(vec![indent(), Span::styled(l, grey)]));
    }

    let none = Picks::default();
    let picks = card.map_or(&none, |c| &c.picks);
    let total = b.parts.len();
    let mut marked = (0, 0);
    for (n, p) in b.parts.iter().enumerate() {
        let from = out.len();
        let on = n == picks.at;
        let picked = picks.picked.get(n).copied().flatten();
        let asks = on && !picks.settled();
        let mut key: Vec<Span<'static>> = Vec::new();
        if asks && p.pick.is_some() {
            key.extend([Span::styled("tab", lavender), Span::styled(" agree", grey)]);
        } else if asks {
            // `tab` does nothing here: said where it is looked for.
            key.push(Span::styled("no guess", grey));
            if place.wide {
                key.push(Span::styled(" · ", grey));
                key.push(Span::styled(format!("1-{}", p.options.len()), lavender));
                key.push(Span::styled(" answer", grey));
            }
        }
        if p.pick.is_none() && b.look_first.is_some() && !look.is_empty() {
            if !key.is_empty() {
                key.push(Span::styled(" · ", grey));
            }
            key.extend(look.iter().cloned());
        }
        let key_w: usize = key.iter().map(Span::width).sum();
        let room = text_w.saturating_sub(if key_w > 0 { key_w + 2 } else { 0 });
        let room = room.max(8);
        for (k, l) in wrap(&p.ask, room).into_iter().enumerate() {
            let lead = if k == 0 {
                vec![
                    Span::raw(" ".repeat(place.indent)),
                    Span::styled(if on { "▸ " } else { "  " }, lavender),
                    Span::styled(pad(&format!("{} of {total}", n + 1), label_w - 2), grey),
                ]
            } else {
                vec![indent()]
            };
            let mut spans = lead;
            spans.push(Span::styled(l, if on { bold } else { Style::new() }));
            out.push(Line::from(spans));
            if k == 0 && key_w > 0 {
                out.right_align(key.clone(), place.edge);
            }
        }
        // The answers, as many to a line as fit; none is ever cut: it is what is sent.
        let room = text_w.saturating_sub(2).max(8);
        let mut row: Vec<Span<'static>> = Vec::new();
        let mut used = 0;
        let flush = |row: &mut Vec<Span<'static>>, out: &mut CardLines| {
            if !row.is_empty() {
                let mut spans = vec![indent(), Span::raw("  ")];
                spans.append(row);
                out.push(Line::from(spans));
            }
        };
        for (k, o) in p.options.iter().enumerate() {
            let (num, words) = match picked {
                Some(x) if x == k => (lavender.add_modifier(Modifier::BOLD), bold),
                Some(_) => (grey, grey),
                None if on => (lavender, Style::new()),
                None => (grey, Style::new()),
            };
            let tag = match p.pick {
                Some(x) if x == k && p.guessed() => "  ← my guess",
                Some(x) if x == k => "  ← I'd say",
                _ => "",
            };
            let tag_w = tag.chars().count();
            let w = 3 + o.chars().count() + tag_w;
            if used > 0 && used + 6 + w > room {
                flush(&mut row, out);
                used = 0;
            }
            if used > 0 {
                row.push(Span::raw(" ".repeat(6)));
                used += 6;
            }
            let mut lines = wrap(o, room.saturating_sub(3 + tag_w).max(8)).into_iter();
            row.push(Span::styled(format!("{}  ", k + 1), num));
            row.push(Span::styled(lines.next().unwrap_or_default(), words));
            row.push(Span::styled(tag, grey));
            used += w;
            for l in lines {
                flush(&mut row, out);
                row = vec![Span::raw("   "), Span::styled(l, words)];
                used = room;
            }
        }
        flush(&mut row, out);
        if p.left_out > 0 {
            let s = if p.left_out == 1 { "" } else { "s" };
            let text = format!("{} longer answer{s} not listed: ", p.left_out);
            out.push(Line::from(vec![
                indent(),
                Span::raw("  "),
                Span::styled(text, grey),
                Span::styled("o", lavender),
                Span::styled(" opens the session", grey),
            ]));
        }
        if on {
            marked = (from, out.len());
        }
    }
    marked
}
