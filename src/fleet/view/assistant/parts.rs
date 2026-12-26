//! A decision that asks several things: one question after the other, each with its own answers
//! and its own suggestion, and one reply built from what is picked. A key answers the marked
//! question only; nothing goes before every question has an answer and `enter` is pressed.

use std::time::{Duration, Instant};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::block::why_lines;
use super::brief::{Brief, Rec};
use super::page::{INDENT, LABEL};
use super::reply::{Reply, Shown};
use super::rich::CardLines;
use super::{wrap, AItem, App, CARD_WIDTH, LABEL_W};
use crate::fleet::guess::lost_for_good;
use crate::fleet::proto::BriefPart;
use crate::fleet::view::app::Action;
use crate::fleet::view::input::Input;
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{AMBER, GREY, LAVENDER};

/// The key that answered a question answers no other for this long: a second press meant for the
/// next one gets through. A pick is never sent by itself and `backspace` undoes it, so a key held
/// down may answer one more.
const SAME_KEY: Duration = Duration::from_millis(250);

/// Where the lines of [`part_lines`] go.
pub(super) struct Place {
    /// The column a question starts at, and the one its text does.
    pub indent: usize,
    pub text: usize,
    /// The right edge.
    pub edge: usize,
    /// How many lines of the owner's own words show at once.
    pub most: usize,
}

impl Place {
    /// On a page `width` wide, and on a card.
    pub fn on_page(width: usize) -> Place {
        Place {
            indent: INDENT,
            text: INDENT + LABEL,
            edge: width.saturating_sub(1),
            most: SAY_MOST,
        }
    }

    pub fn on_card(width: usize) -> Place {
        Place {
            indent: 1,
            text: LABEL_W,
            edge: width.min(CARD_WIDTH).saturating_sub(1),
            most: SAY_MOST,
        }
    }

    /// How many characters a row that is being typed holds, with a column for the cursor.
    pub fn typing_room(&self) -> usize {
        self.edge.saturating_sub(self.text + 1).max(8)
    }
}

impl App {
    /// The open decision when it asks several things.
    fn parts_open(&self) -> Option<(AItem, Brief)> {
        self.card_brief()
            .filter(|(_, b)| matches!(b.rec, Rec::Parts))
    }

    /// The question the keys answer now (from 0; none when all have an answer), and the open
    /// decision's brief.
    pub(super) fn part_marked(&self) -> Option<(Option<usize>, Brief)> {
        let (i, b) = self.parts_open()?;
        Some((self.shown_of(&i, &b).reply.at, b))
    }

    /// `tab`: the suggestion for the marked question. `None` when the decision asks one thing.
    pub(super) fn part_agree(&mut self, now: Instant) -> Option<Action> {
        let (at, b) = self.part_marked()?;
        match at.and_then(|at| b.parts.get(at)).map(|p| p.pick) {
            Some(Some(n)) => self.part_answer(n, '\t', now),
            Some(None) => {
                self.set_status("no suggestion for this question: pick one", false, now);
                Some(Action::None)
            }
            // All answered: `tab` never changes one that was picked.
            None => Some(Action::None),
        }
    }

    /// Answer the marked question with option `n`, and mark the next without an answer. Nothing
    /// is sent. `key`: what was pressed. `None` when there is no such option.
    pub(super) fn part_answer(&mut self, n: usize, key: char, now: Instant) -> Option<Action> {
        let (_, b) = self.parts_open()?;
        let r = self.reply_mut()?;
        let again = r.key.is_some_and(|(k, until)| k == key && now < until);
        if again || r.shut.is_some_and(|until| now < until) {
            // As long as the same key is: at any speed that loses one, what follows is lost too.
            r.shut = Some(now + SAME_KEY);
            let text = match r.at {
                None => "too fast, ignored: press again".to_owned(),
                Some(at) => format!("too fast, ignored: question {} is next", at + 1),
            };
            self.set_status(text, false, now);
            return Some(Action::None);
        }
        let Some(at) = r.at else {
            self.set_status("backspace changes an answer", false, now);
            return Some(Action::None);
        };
        let option = b.parts.get(at)?.options.get(n)?.clone();
        if r.typed(at).is_some() {
            let text = format!(
                "question {} has your words: space edits them, ctrl+c clears them",
                at + 1
            );
            self.set_status(text, false, now);
            return Some(Action::None);
        }
        r.pick(at, option);
        r.key = Some((key, now + SAME_KEY));
        r.shut = None;
        r.go_on();
        self.note_asks();
        self.part_in_sight();
        Some(Action::None)
    }

    /// `backspace`: the question before, with the answers as they are.
    pub(super) fn part_back(&mut self) {
        if self.parts_open().is_none() || self.assistant.here().is_none() {
            return;
        }
        let begun = self.assistant.reply().is_some();
        if let Some(r) = self.reply_mut().filter(|_| begun) {
            r.at = Some(r.at.unwrap_or(r.asked().len()).saturating_sub(1));
            r.key = None;
            r.shut = None;
        }
        self.part_in_sight();
    }

    /// Scroll the full card so the marked question, what is being typed or what `enter` does shows (a page
    /// does it by itself).
    pub(super) fn part_in_sight(&mut self) {
        if !self.assistant.card_open() {
            self.page_follow();
            return;
        }
        let lines = self.assistant_card_lines(self.width as usize, self.page, self.wall_ms());
        // Without the rows that say there is more above and below.
        let rows = self.page.saturating_sub(1).max(1);
        if let (Some((from, end)), Some(c)) = (lines.in_sight(rows), self.assistant.card.as_mut()) {
            if end > c.scroll + rows {
                c.scroll = end - rows;
            }
            c.scroll = c.scroll.min(from.max(end.saturating_sub(rows)));
        }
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

/// The questions under each other: an answered one is the line that is sent; the marked one shows
/// whole, with its answers under it. `look`: the key that shows what to look at first, on the question that waits for it. `whys`: why each has its
/// suggestion, in its place.
pub(super) fn part_lines(
    out: &mut CardLines,
    b: &Brief,
    shown: &Shown,
    place: &Place,
    look: Vec<Span<'static>>,
    whys: &[String],
) {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let grey = Style::new().fg(GREY);
    let lavender = Style::new().fg(LAVENDER);
    let label_w = place.text - place.indent;
    let text_w = place.edge.saturating_sub(place.text).max(8);
    let indent = || Span::raw(" ".repeat(place.text));
    let r = &shown.reply;
    let total = b.parts.len();
    let lines = r.lines();
    // Said once: on the sign-off that waits for it, else on the first question with no pick.
    let open = |(n, p): (usize, &BriefPart)| p.pick.is_none() && !r.given(n);
    let waits = b.look_first.as_ref().and_then(|_| {
        let parts = || b.parts.iter().enumerate();
        let signs = |p: &(usize, &BriefPart)| open(*p) && p.1.sign_off == Some(true);
        (parts().find(signs))
            .or_else(|| parts().find(|p| open(*p)))
            .map(|(n, _)| n)
    });
    let all = out.len();
    let mut long = false;
    for (n, p) in b.parts.iter().enumerate() {
        let from = out.len();
        let typed = r.typed(n).is_some();
        // While y/n is asked, only what goes out: nothing answers a question then.
        let on = r.at == Some(n) && !shown.asked && !shown.waiting;
        let number = |mark: &str, style: Style| {
            vec![
                Span::raw(" ".repeat(place.indent)),
                Span::styled(mark.to_owned(), style),
                Span::styled(pad(&format!("{} of {total}", n + 1), label_w - 2), grey),
            ]
        };
        if let Some(line) = lines.get(n).cloned().flatten().filter(|_| !on) {
            let guess = r.typed(n).is_none() && p.guessed() && r.of[n].ticked() == p.pick;
            let (mark, style) = if shown.waiting {
                ("  ", grey)
            } else {
                ("✓ ", bold)
            };
            let mut lead = Some(number(mark, style));
            for l in line.split('\n').flat_map(|l| wrap_words(l, text_w)) {
                let mut spans = lead.take().unwrap_or_else(|| vec![indent()]);
                spans.push(Span::styled(l, style));
                out.push(Line::from(spans));
            }
            if guess {
                let tag = "  ← my guess";
                match out.lines.last_mut() {
                    Some(l) if l.width() + tag.chars().count() <= place.edge => {
                        l.spans.push(Span::styled(tag, grey));
                    }
                    _ => out.push(Line::from(vec![indent(), Span::styled(tag.trim(), grey)])),
                }
            }
            out.whole.push((from, out.len()));
            // Only typed lines are ever out of sight while what sending does is said, or asked.
            if (shown.asked || shown.tells) && long && !typed {
                out.pinned.push((from, out.len()));
            }
            long |= typed;
            continue;
        }
        let picked = r.of[n].ticked().filter(|_| r.typed(n).is_none());
        let own = r.typed(n).is_some() || (on && shown.writing);
        let mut key: Vec<Span<'static>> = Vec::new();
        if on && !r.given(n) && !own && p.pick.is_some() {
            key.extend([Span::styled("tab", lavender), Span::styled(" agree", grey)]);
        } else if on
            && !b.offers()
            && !r.given(n)
            && [&p.ask, &p.label]
                .iter()
                .any(|t| lost_for_good(t).is_some())
        {
            // `tab` does nothing here: said where it is looked for.
            key.push(Span::styled("no pick: can't be undone", grey));
        }
        if waits == Some(n) && !look.is_empty() && !shown.asked {
            if !key.is_empty() {
                key.push(Span::styled(" · ", grey));
            }
            key.extend(look.iter().cloned());
        }
        if shown.asked {
            key = vec![Span::styled("goes without an answer", grey)];
        }
        let key_w: usize = key.iter().map(Span::width).sum();
        let taken = if key_w > 0 { key_w + 2 } else { 0 };
        // A question is not broken for the key: that goes by its answers then.
        let below = p.ask.chars().count() > text_w.saturating_sub(taken) && !shown.asked;
        let room = text_w.saturating_sub(if below { 0 } else { taken }).max(8);
        for (k, l) in wrap(&p.ask, room).into_iter().enumerate() {
            let mut spans = if k == 0 {
                number(if on { "▸ " } else { "  " }, lavender)
            } else {
                vec![indent()]
            };
            let style = match (on, shown.asked) {
                (true, _) => bold,
                (_, true) => grey,
                _ => Style::new(),
            };
            spans.push(Span::styled(l, style));
            out.push(Line::from(spans));
            if k == 0 && key_w > 0 && !below {
                out.right_align(key.clone(), place.edge);
            }
        }
        if shown.asked {
            if long {
                out.pinned.push((from, out.len()));
            }
            continue;
        }
        // The answers, as many to a line as fit; none is ever cut: it is what is sent.
        let at = out.len();
        let room = text_w
            .saturating_sub(2 + if below { taken } else { 0 })
            .max(8);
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
            let ticked = picked == Some(k);
            let (num, words) = match picked {
                Some(_) if ticked => (bold, bold),
                Some(_) if on && !own => (lavender, grey),
                _ if own || picked.is_some() => (grey, grey),
                None if on && r.asking().is_some() => (lavender, grey),
                // The ask is for all of them.
                None if r.asking().is_some() => (grey, grey),
                None if on => (lavender, Style::new()),
                _ => (grey, Style::new()),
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
            let mark = if ticked {
                "✓".to_owned()
            } else {
                (k + 1).to_string()
            };
            row.push(Span::styled(format!("{mark}  "), num));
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
        if below && key_w > 0 && out.len() > at {
            let after = out.lines.split_off(at + 1);
            out.right_align(key, place.edge);
            out.lines.extend(after);
        }
        out.whole.push((from, out.len()));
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
        if own {
            say_lines(out, r, n, shown.writing, place);
        }
        if let Some(why) = whys.get(n).filter(|_| !own) {
            why_lines(out, why, place.indent, place.text, text_w);
        }
        if on {
            out.keep = Some((from, out.len()));
        }
    }
    if out.keep.is_none() {
        out.keep = Some((all, out.len()));
    }
}

/// How many lines of the owner's own words show at once.
pub(super) const SAY_MOST: usize = 8;

/// The owner's own words at question `n` of `r`, after their label, as they were typed.
fn say_lines(out: &mut CardLines, r: &Reply, n: usize, writing: bool, place: &Place) {
    let to = match r.item.name.as_str() {
        "" => "as typed".to_owned(),
        name => format!("to {name}, as typed"),
    };
    typed_lines(
        out,
        SAY,
        &r.of[n].words,
        writing.then_some(to.as_str()),
        place,
    );
}

/// `text` as it was typed, after `label`. `writing`: what stands in its place while it is empty;
/// the cursor is in it, and past [`Place::most`] lines it shows those around that.
pub(super) fn typed_lines(
    out: &mut CardLines,
    label: &str,
    text: &Input,
    writing: Option<&str>,
    place: &Place,
) {
    let start = out.len();
    // Bold is what goes out.
    let style = match label {
        KEPT => Style::new(),
        _ => Style::new().add_modifier(Modifier::BOLD),
    };
    let grey = Style::new().fg(GREY);
    let mut lead = Some(format!(
        "{}{}",
        " ".repeat(place.indent),
        pad(label, place.text - place.indent)
    ));
    let mut row = |out: &mut CardLines, text: String, style: Style| {
        let lead = lead.take().unwrap_or_else(|| " ".repeat(place.text));
        let mut spans = vec![Span::styled(lead, grey)];
        spans.extend(super::tag_spans(&text, style));
        out.push(Line::from(spans));
    };
    if let Some(hint) = writing.filter(|_| text.is_empty()) {
        out.cursor = Some((out.len(), place.text));
        row(out, hint.to_owned(), grey);
        return;
    }
    let chars: Vec<char> = text.text.chars().collect();
    let rows = text.rows(place.typing_room());
    let cursor = text.cursor.min(chars.len());
    let on = (rows.iter()).rposition(|(a, _)| *a <= cursor).unwrap_or(0);
    let on = if writing.is_some() { on } else { 0 };
    let from = (on + 1).saturating_sub(place.most);
    let to = from.saturating_add(place.most).min(rows.len());
    let count = |n: usize| if n == 1 { "line" } else { "lines" };
    if from > 0 {
        row(out, format!("↑ {from} {}", count(from)), grey);
    }
    for (k, (a, b)) in rows[from..to].iter().enumerate() {
        if writing.is_some() && from + k == on {
            out.cursor = Some((out.len(), place.text + cursor - a));
        }
        row(out, chars[*a..*b].iter().collect(), style);
    }
    if label == SAY {
        out.must.push((start, out.len()));
    }
    let below = rows.len() - to;
    if below > 0 {
        row(out, format!("↓ {below} {}", count(below)), grey);
    }
}

/// The note of a "that was wrong", being typed.
pub(super) fn note_lines(out: &mut CardLines, text: &Input, place: &Place) {
    typed_lines(out, "Note", text, Some("what was wrong? (optional)"), place);
}

/// The label of words that go when the rest does.
const SAY: &str = "You say";
/// The label of words that are kept and not sent.
const KEPT: &str = "Kept";

/// The words of `r` whose question is no longer asked. `writing`: the owner is at one of them.
pub(super) fn gone_lines(out: &mut CardLines, r: &Reply, writing: bool, place: &Place) {
    // While words are typed `space` is one of them.
    let keys = match writing {
        true => "ctrl+y puts it in",
        false => "space then ctrl+y puts it in",
    };
    let room = place.edge.saturating_sub(place.text).max(8);
    let asked = r.asked().len();
    for (n, g) in r.of.iter().enumerate().skip(asked) {
        let from = out.len();
        let here = writing && r.at == Some(n);
        let (label, what, color) = match (&g.q, here) {
            (_, true) => (
                "You say",
                "that question is gone, not sent".to_owned(),
                AMBER,
            ),
            (Some(q), _) => (KEPT, format!("for \"{}\", no longer asked", q.label), GREY),
            _ => (KEPT, "from before it asked several things".to_owned(), GREY),
        };
        typed_lines(out, label, &g.words, here.then_some(""), place);
        // On two lines it breaks before the keys.
        let whole = format!("{what} · {keys}");
        let hint = match here {
            true => wrap(&what, room),
            false if whole.chars().count() <= room => vec![whole],
            false => [wrap(&what, room), wrap(keys, room)].concat(),
        };
        for l in hint {
            let lead = Span::raw(" ".repeat(place.text));
            out.push(Line::from(vec![
                lead,
                Span::styled(l, Style::new().fg(color)),
            ]));
        }
        if here {
            out.keep = Some((from, out.len()));
        }
    }
}

/// The owner's own words `r` for a row that is no open decision.
pub(super) fn row_words(out: &mut CardLines, r: &Reply, writing: bool, place: &Place) {
    let at = r.at.filter(|_| writing && !r.at_gone());
    // The rest of the reply stays in sight around the one that is written.
    let mut rest = Input::default();
    let lines = r.lines().into_iter().enumerate();
    let lines = lines.filter(|(n, _)| at != Some(*n));
    let lines: Vec<String> = lines.filter_map(|(_, l)| l).collect();
    rest.set(&lines.join("\n"));
    if !rest.is_empty() {
        typed_lines(out, SAY, &rest, None, place);
    }
    if let Some(at) = at {
        say_lines(out, r, at, true, place);
    }
}

/// `line` in rows of `width`, every space of it kept.
pub(super) fn wrap_words(line: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    crate::fleet::view::input::wrap_row(&chars, width.max(1))
        .into_iter()
        .map(|(a, b)| chars[a..b].iter().collect::<String>().trim_end().to_owned())
        .collect()
}
