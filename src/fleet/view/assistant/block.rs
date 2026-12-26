//! One open decision, as its project's page and its card draw it: what it is called, what it
//! needs of the owner, what is going on a fact to a line, then the answers with the suggested one
//! marked, and why. Everything is said once, each thing in its own place.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::asks::NAME_MOST;
use super::brief::{self, Brief, Rec};
use super::home::{clip, ends};
use super::parts::{self, SAY_MOST};
use super::reply::{Reply, Shown};
use super::rich::{CardLines, Linker};
use super::{
    answer_key, asked, item_peek, one_line, option_label, wrap, AItem, App, Card, Open, Source,
    SENT_KINDS,
};
use crate::fleet::proto::ItemBrief;
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{AMBER, GREY, LAVENDER};

/// The lines what it needs, and why, take at most.
const NEEDS: usize = 2;
const WHY: usize = 2;
/// A title made from an older brief's sentence is cut at a word past this.
const TITLE: usize = 40;
/// And up to how many such a title is not cut at all.
const WHOLE: usize = 48;

/// What of a decision there is room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fit {
    /// The blank line between the facts and the answers.
    pub gap: bool,
    /// How many facts show.
    pub facts: usize,
    pub why: bool,
    /// Of a dialog: the rows of what the session said before it asked, those of what happened
    /// since, and all of what it says of the options the pointer is not on.
    pub said: usize,
    /// Of a job: the head of the table that its steps are in.
    pub table: bool,
    pub since: usize,
    pub told: bool,
    /// What the options say of themselves, else only that of the one the pointer is on.
    pub about: bool,
    /// Then that one's, too.
    pub here: bool,
    /// Before all of the answers go: how many rows of what each question asks.
    pub asks: usize,
    /// How many rows of a question, from its end, and of what follows it.
    pub ask: usize,
    pub after: usize,
}

impl Fit {
    pub const ALL: Fit = Fit {
        gap: true,
        facts: ItemBrief::FACTS,
        why: true,
        said: 2,
        table: true,
        since: 2,
        told: true,
        about: true,
        here: true,
        asks: super::dialog::ASK_MOST,
        ask: usize::MAX,
        after: usize::MAX,
    };

    /// What of a decision goes on its card, in the order it gives way there, as on the page: never
    /// what it is called, what it needs nor its answers.
    pub const CARD: [Fit; 5] = {
        let (tight, two, bare) = (
            Fit {
                gap: false,
                ..Fit::ALL
            },
            Fit {
                gap: false,
                facts: 2,
                ..Fit::ALL
            },
            Fit {
                gap: false,
                facts: 2,
                why: false,
                ..Fit::ALL
            },
        );
        [Fit::ALL, tight, two, bare, Fit { facts: 0, ..bare }]
    };

    /// The least of a dialog on the page.
    pub const LEAST: Fit = Fit {
        gap: false,
        facts: 0,
        why: false,
        said: 0,
        table: false,
        since: 1,
        told: false,
        about: true,
        here: true,
        asks: 0,
        ask: usize::MAX,
        after: usize::MAX,
    };

    /// The same of a dialog.
    pub const DIALOG: [Fit; 4] = {
        let tight = Fit {
            gap: false,
            ..Fit::ALL
        };
        let told = Fit {
            told: false,
            ..tight
        };
        [Fit::ALL, tight, told, Fit { since: 1, ..told }]
    };
}

/// Where a decision's lines go.
pub(super) struct Frame {
    /// Before the title.
    pub lead: Span<'static>,
    /// The column its own lines start at, the one their text does, and the right edge.
    pub indent: usize,
    pub text: usize,
    pub edge: usize,
    pub fit: Fit,
    /// All of what the session said of its own options.
    pub full: bool,
}

impl App {
    /// The decision `i` with its brief `b`. `right`: what goes at the right of its title.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn decision_block(
        &self,
        i: &AItem,
        title: &str,
        b: &Brief,
        card: Option<&Card>,
        right: Vec<Span<'static>>,
        f: &Frame,
        now_ms: u64,
    ) -> CardLines {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let w = |s: &[Span]| s.iter().map(Span::width).sum::<usize>();
        let mut out = CardLines::default();
        let room = f.edge.saturating_sub(w(&right) + f.lead.width() + 2);
        // What it needs is dropped only for a title that says it as drawn.
        let title = clip(title, room);
        out.push(ends(
            vec![f.lead.clone(), Span::styled(title.clone(), bold)],
            right,
            f.edge,
        ));

        let open = self.assistant_open_of(i);
        let peek = card.and_then(|c| item_peek(i, c.peek.as_ref()));
        let (target, asked_in) = self.item_target(i);
        let linker = Linker {
            target: target.as_ref(),
            asked_in,
            prs: open.as_ref().map_or(&[], Open::prs),
            repo: crate::fleet::looks::repo_of(&i.project),
            looks: &i.looks,
            names: None,
            of: None,
        };
        let text_w = f.edge.saturating_sub(f.text).max(8);
        let label = |l: &str| {
            let l = pad(l, f.text - f.indent);
            Span::styled(format!("{}{l}", " ".repeat(f.indent)), grey)
        };
        let from = out.len();
        let facts = brief::told(b);
        let hidden = more_facts(&facts, f.fit.facts);
        let shown = facts.len().min(f.fit.facts);
        if let Some(needs) = needs_line(b, &title) {
            let lead = || vec![Span::raw(" ".repeat(f.indent))];
            let style = if b.needs_amber {
                Style::new().fg(AMBER)
            } else {
                grey
            };
            let room = f.edge.saturating_sub(f.indent).max(8);
            // All of it on the card: nothing has more.
            let most = (!f.full).then_some(NEEDS);
            out.wrapped(lead(), lead(), &needs, linker, room, most, style);
        }
        if let Some(more) = hidden.as_ref().filter(|_| shown == 0) {
            // With no fact to stand behind, behind what it needs.
            let used = out.lines.last().map_or(0, Line::width);
            let beside = out.len() > from && used + 2 + more.chars().count() <= f.edge;
            match out.lines.last_mut().filter(|_| beside) {
                Some(l) => l.spans.push(Span::styled(format!("  {more}"), grey)),
                None => out.push(Line::from(vec![
                    Span::raw(" ".repeat(f.indent)),
                    Span::styled(more.clone(), grey),
                ])),
            }
        }

        // One fact to a line, its state said once for a run of them.
        let mut state = "";
        for (n, (l, text)) in facts.into_iter().take(shown).enumerate() {
            let more = match &hidden {
                Some(more) if n + 1 == shown => format!("  {more}"),
                _ => String::new(),
            };
            let lead = vec![label(if l == state { "" } else { l })];
            let room = text_w.saturating_sub(more.chars().count()).max(8);
            let blank = vec![Span::raw(" ".repeat(f.text))];
            // A long one is cut on the page, and whole on the card.
            let most = (!f.full).then_some(1);
            out.wrapped(lead, blank, &text, linker, room, most, Style::new());
            if let Some(last) = out.lines.last_mut().filter(|_| !more.is_empty()) {
                last.spans.push(Span::styled(more, grey));
            }
            state = l;
        }
        let several = matches!(b.rec, Rec::Parts);
        let look = self.page_pr(i, b);
        let rowed = !i.looks.is_empty() || self.gave_no_link(i, b);
        // The row has its own key.
        let look = look.filter(|_| !rowed);
        if let (true, Some(l), None, false) = (several, &b.look_first, &look, rowed) {
            // With no pull request to name on its key, what to look at has its own line.
            out.push(Line::from(vec![
                label("Look first"),
                Span::raw(clip(l, text_w)),
            ]));
        }
        // Colour is for what needs the owner: a pull request's number is only underlined.
        out.plain_links(from);
        let answers = super::picks(i, peek, open.as_ref()).0;
        self.todo_row(&mut out, i, b, &answers, linker, f);
        self.look_row(&mut out, i, b, f);

        // A reply the assistant sent: on the card, what it was asked; and what it said.
        let sent = SENT_KINDS.contains(&i.kind.as_str());
        if sent {
            let blank = || vec![Span::raw(" ".repeat(f.text))];
            if let Some(q) = brief::question_text(i, peek).filter(|_| f.full) {
                let lead = vec![label("It asked")];
                out.wrapped(lead, blank(), &q, linker, text_w, Some(3), Style::new());
            }
            let head = match i.kind.as_str() {
                "guessed" => "I guessed",
                _ if f.full => "I answered",
                _ => "I said",
            };
            let reply = i.reply.as_deref().map(one_line).filter(|r| !r.is_empty());
            let reply = reply.map_or_else(|| "(not kept)".to_owned(), |r| format!("\"{r}\""));
            let most = if f.full { usize::MAX } else { 3 };
            for (n, l) in wrap(&reply, text_w).into_iter().take(most).enumerate() {
                let lead = label(if n == 0 { head } else { "" });
                out.push(Line::from(vec![lead, Span::styled(l, bold)]));
            }
        }
        if f.fit.gap {
            out.push(Line::raw(""));
        }

        let key = |k: &str, w: &str| {
            vec![
                Span::styled(k.to_owned(), lavender),
                Span::styled(format!(" {w}"), grey),
            ]
        };
        let look = look
            .map(|p| key("b", &format!("look at #{}", p.number)))
            .unwrap_or_default();
        let shown = self.shown_of(i, b);
        let place = parts::Place {
            indent: f.indent,
            text: f.text,
            edge: f.edge,
            // All of what goes out can be read before it does.
            most: if shown.asked { usize::MAX } else { SAY_MOST },
        };
        let asking = shown.reply.asking().is_some();
        let mut why = brief::why_shown(b, self.assistant_level_of(i))
            .filter(|_| f.fit.why && !several && !shown.asked);
        let owed_at = out.len();
        if let Some(o) = &b.owed {
            self.owed_line(&mut out, o, &shown, f, now_ms);
        }
        let owed_at = (owed_at, out.len());
        let answers_at = out.len();
        if several && shown.reply.several() {
            let whys = if f.fit.why && !shown.waiting {
                brief::why_of_parts(b)
            } else {
                Vec::new()
            };
            let from = out.len();
            parts::part_lines(&mut out, b, &shown, &place, look, &whys);
            if shown.waiting && !asking {
                self.take_up_line(&mut out, from, f);
            }
        } else {
            let right = match &b.rec {
                _ if shown.reply.answers() > 0 || shown.writing || shown.noting => Vec::new(),
                Rec::Open => key("tab", "open"),
                Rec::Keep => key("tab", "keep"),
                Rec::NoLean(_) | Rec::Parts => look,
                _ => key("tab", "agree"),
            };
            let from = out.len();
            self.answer_lines(&mut out, i, b, card, &shown, right, f);
            let r = &shown.reply;
            if shown.waiting && asking {
                // Its own line has the key.
            } else if shown.waiting {
                self.said_lines(&mut out, r, from, f);
            } else if r.typed(0).is_some() || (shown.writing && !r.at_gone()) {
                parts::row_words(&mut out, r, shown.writing, &place);
            }
            if shown.writing || shown.asked || shown.waiting {
                out.keep = Some((from, out.len()));
            }
        }
        if asking && !shown.writing {
            out.keep = Some(owed_at);
        }
        parts::gone_lines(&mut out, &shown.reply, shown.writing, &place);
        if let Some(c) = self.assistant.compose.as_ref().filter(|c| c.id == i.id) {
            let from = out.len();
            parts::note_lines(&mut out, &c.text, &place);
            out.keep = Some((from, out.len()));
        }
        if self.assistant.here() == Some(i.id) {
            self.sending_lines(&mut out, (f.indent, f.text, f.edge), answers_at);
        }
        if let Some(why) = why.take() {
            why_lines(&mut out, &why, f.indent, f.text, text_w);
        }
        out
    }

    /// The owner's words at the decision `i` that is no longer open: those that were not sent, or
    /// what is made of them.
    pub(super) fn kept_words(&self, out: &mut CardLines, i: &AItem, b: &Brief, f: &Frame) {
        let shown = self.shown_of(i, b);
        let place = parts::Place {
            indent: f.indent,
            text: f.text,
            edge: f.edge,
            most: if shown.asked { usize::MAX } else { SAY_MOST },
        };
        let from = out.len();
        let r = &shown.reply;
        if shown.waiting && r.asking().is_none() {
            self.said_lines(out, r, from, f);
        } else if r.typed(0).is_some() || (shown.writing && !r.at_gone()) {
            parts::row_words(out, r, shown.writing, &place);
        }
        if out.len() > from {
            out.keep = Some((from, out.len()));
        }
        parts::gone_lines(out, r, shown.writing, &place);
        if let Some(c) = self.assistant.compose.as_ref().filter(|c| c.id == i.id) {
            let from = out.len();
            parts::note_lines(out, &c.text, &place);
            out.keep = Some((from, out.len()));
        }
        if self.assistant.here() == Some(i.id) {
            self.sending_lines(out, (f.indent, f.text, f.edge), from);
        }
    }

    /// The words of `r` that did not go, and at one of the lines from `at` on the key that takes them
    /// up.
    fn said_lines(&self, out: &mut CardLines, r: &Reply, at: usize, f: &Frame) {
        let grey = Style::new().fg(GREY);
        let text_w = f.edge.saturating_sub(f.text).max(8);
        // One that rests never went; one that came back did.
        let mut said = Some(if r.rests() { "Not sent" } else { "You said" });
        for l in answer_wrap(&r.text(), text_w) {
            let label = pad(said.take().unwrap_or_default(), f.text - f.indent);
            out.push(Line::from(vec![
                Span::styled(format!("{}{label}", " ".repeat(f.indent)), grey),
                Span::styled(l, grey),
            ]));
        }
        self.take_up_line(out, at, f);
    }

    /// Under the answers at the cursor, which start at line `answers`: what sending them does,
    /// after the key that does it, where that would send now; and "Send anyway?" while that is
    /// asked. `at`: the column its own lines start at, the one their text does and the right edge.
    /// Both stay on screen however long the reply is.
    pub(super) fn sending_lines(
        &self,
        out: &mut CardLines,
        at: (usize, usize, usize),
        answers: usize,
    ) {
        let (indent, text, edge) = at;
        let st = &self.assistant;
        let asked = st.confirming();
        let from = out.len();
        let asks = self.send_asks().filter(|_| asked || self.enter_sends());
        let (pieces, own) = match asked {
            true => self.anyway(asks.as_ref()),
            false => (
                asks.map_or(Vec::new(), |a| a.pieces(NAME_MOST, false)),
                false,
            ),
        };
        if !pieces.is_empty() {
            let key = if asked { "y" } else { "enter" };
            let mut lead = vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(pad(key, text - indent), Style::new().fg(LAVENDER)),
            ];
            for l in wrap_spans(act_spans(pieces), edge.saturating_sub(text).max(8)) {
                lead.extend(l);
                out.push(Line::from(lead));
                lead = vec![Span::raw(" ".repeat(text))];
            }
        }
        if asked {
            let room = edge.saturating_sub(indent).max(8);
            let amber = Style::new().fg(AMBER);
            for l in self.asked_lines(own).iter().flat_map(|l| wrap(l, room)) {
                let lead = Span::raw(" ".repeat(indent));
                out.push(Line::from(vec![lead, Span::styled(l, amber)]));
            }
        }
        if out.len() == from {
            return;
        }
        out.pinned.push((from, out.len()));
        // What is being written has the screen first.
        if asked || !st.writing() {
            let first = out.keep.map_or(answers, |(first, _)| first);
            out.keep = Some((first, out.len()));
        }
    }

    /// `tab your answers again`, at the right of line `at` or, where that is full, under the last.
    fn take_up_line(&self, out: &mut CardLines, at: usize, f: &Frame) {
        let key = vec![
            Span::styled("tab", Style::new().fg(LAVENDER)),
            Span::styled(" your answers again", Style::new().fg(GREY)),
        ];
        let w: usize = key.iter().map(Span::width).sum();
        let at = (at..out.len()).find(|n| out.lines[*n].width() + 2 + w <= f.edge);
        match at {
            Some(at) => {
                let after = out.lines.split_off(at + 1);
                out.right_align(key, f.edge);
                out.lines.extend(after);
            }
            None => {
                let mut l = vec![Span::raw(" ".repeat(f.text))];
                l.extend(key);
                out.push(Line::from(l));
            }
        }
    }

    /// The answers to one question, one to a line: the suggested one has the label, and is printed
    /// here only. `right`: the key that acts on the suggestion. The ticked one has the tick in its
    /// number's place.
    #[allow(clippy::too_many_arguments)]
    fn answer_lines(
        &self,
        out: &mut CardLines,
        i: &AItem,
        b: &Brief,
        card: Option<&Card>,
        shown: &Shown,
        right: Vec<Span<'static>>,
        f: &Frame,
    ) {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let grey = Style::new().fg(GREY);
        let lavender = Style::new().fg(LAVENDER);
        let text_w = f.edge.saturating_sub(f.text).max(8);
        let label = |l: &str| {
            let l = pad(l, f.text - f.indent);
            Span::styled(format!("{}{l}", " ".repeat(f.indent)), grey)
        };
        let right_w: usize = right.iter().map(Span::width).sum();
        let beside = text_w.saturating_sub(if right_w > 0 { right_w + 2 } else { 0 });
        let open = self.assistant_open_of(i);
        let peek = card.and_then(|c| item_peek(i, c.peek.as_ref()));
        let (list, source) = match card {
            Some(_) => self.assistant.card_picks(i, open.as_ref(), Some(b)),
            None => (Vec::new(), Source::ReadyMade),
        };
        let mine = match &b.rec {
            Rec::Say(t) => list.iter().position(|a| answer_key(a) == answer_key(t)),
            _ => None,
        };
        // Once there is an answer, only that is bold.
        let r = &shown.reply;
        let own = r.typed(0).is_some() || shown.writing;
        let one = r.of[0]
            .pick
            .as_deref()
            .filter(|_| r.typed(0).is_none() && !shown.waiting);
        let said = match one {
            _ if own => grey,
            Some(_) => grey,
            None if b.guess => Style::new(),
            None => bold,
        };
        if mine.is_none() && !matches!(b.rec, Rec::Ask(_)) {
            // It is none of the answers, or no reply at all: a line of its own above them.
            let (head, words, style) = match &b.rec {
                Rec::Say(t) => (b.says(), format!("\"{}\"", option_label(t)), said),
                other => {
                    let quiet = matches!(other, Rec::NoLean(_));
                    let head = if quiet { "No pick" } else { "I'd do" };
                    let style = if quiet { grey } else { Style::new() };
                    let words = other.words().unwrap_or_default();
                    // On the page one line of why there is none is enough.
                    let words = if quiet && !f.full {
                        clip(&words, beside)
                    } else {
                        words
                    };
                    let old = b
                        .looks()
                        .filter(|_| i.looks.is_empty() && !self.gave_no_link(i, b));
                    (old.unwrap_or(head), words, style)
                }
            };
            for (n, l) in wrap_even(&words, beside).into_iter().enumerate() {
                let lead = label(if n == 0 { head } else { "" });
                out.push(Line::from(vec![lead, Span::styled(l, style)]));
                if n == 0 && right_w > 0 {
                    out.right_align(right.clone(), f.edge);
                }
            }
        }
        let questions = asked(peek);
        let sent = SENT_KINDS.contains(&i.kind.as_str());
        if list.is_empty() && questions.len() > 1 && !sent && !f.full {
            // Its card lists them.
            out.push(Line::from(vec![
                label(""),
                Span::styled(format!("It asks {} questions: ", questions.len()), grey),
                Span::styled("→", lavender),
                Span::styled(" shows them", grey),
            ]));
        }

        let picked = one.and_then(|t| list.iter().position(|a| answer_key(a) == answer_key(t)));
        if let Some(t) = one.filter(|_| picked.is_none()) {
            // It is none of the answers listed now: all of it has a line of its own.
            for (n, l) in answer_wrap(t, text_w.saturating_sub(3).max(8))
                .into_iter()
                .enumerate()
            {
                let mark = if n == 0 { "✓  " } else { "   " };
                let lead = vec![label(""), Span::styled(mark, bold), Span::styled(l, bold)];
                out.push(Line::from(lead));
            }
        }
        let answers: Vec<String> = list.iter().map(|a| option_label(a)).collect();
        let shared = shared_opening(&answers);
        // What the session said of each of its own options.
        let abouts: Vec<String> = (0..answers.len())
            .map(|n| {
                questions
                    .first()
                    .filter(|_| source == Source::Options)
                    .and_then(|q| q.options.get(n))
                    .and_then(|o| o.description.as_deref())
                    .map(one_line)
                    .unwrap_or_default()
            })
            .collect();
        let widest = answers.iter().map(|a| a.chars().count()).max().unwrap_or(0);
        for (n, a) in answers.iter().enumerate() {
            let from = out.len();
            let on = mine == Some(n);
            let (num, words) = match picked {
                _ if own || shown.waiting => (grey, grey),
                Some(p) if p == n => (bold, bold),
                // Another can still be picked.
                _ if (one.is_some() || r.asking().is_some()) && !shown.asked => (lavender, grey),
                _ if one.is_some() => (grey, grey),
                _ if on => (lavender, said),
                _ => (lavender, Style::new()),
            };
            let num = if shown.noting { grey } else { num };
            let mark = if picked == Some(n) && !own {
                "✓".to_owned()
            } else {
                (n + 1).to_string()
            };
            let key = on && right_w > 0;
            let room = if key { beside } else { text_w }.saturating_sub(3).max(8);
            // All of it: it is what its number sends.
            let mut opening = if n > 0 && picked.is_none() { shared } else { 0 };
            let lines = answer_wrap(a, room);
            let one = lines.len() == 1;
            for (k, l) in lines.into_iter().enumerate() {
                let mut spans = if k == 0 {
                    let head = label(if on { b.says() } else { "" });
                    vec![head, Span::styled(format!("{mark}  "), num)]
                } else {
                    vec![Span::raw(" ".repeat(f.text + 3))]
                };
                let cut = opening.min(l.chars().count());
                // The space a line broke at counts for the opening too.
                opening = opening.saturating_sub(cut + 1);
                let at = l.char_indices().nth(cut).map_or(l.len(), |(at, _)| at);
                let (same, own) = l.split_at(at);
                if !same.is_empty() {
                    spans.push(Span::styled(same.to_owned(), grey));
                }
                spans.push(Span::styled(own.to_owned(), words));
                out.push(Line::from(spans));
                if k == 0 && key {
                    out.right_align(right.clone(), f.edge);
                }
            }
            out.whole.push((from, out.len()));
            let about = &abouts[n];
            if about.is_empty() {
                continue;
            }
            let used = a.chars().count();
            if !f.full {
                let left = room.saturating_sub(used + 3);
                if one && !key && left >= 24 {
                    let text = format!("   {}", clip(about, left));
                    if let Some(last) = out.lines.last_mut() {
                        last.spans.push(Span::styled(text, grey));
                    }
                }
                continue;
            }
            // Beside the answers where they are short, else under each.
            let col = widest + 4;
            let beside = room.saturating_sub(col);
            if one && beside >= 24 && widest <= room / 2 {
                for (k, l) in wrap(about, beside).into_iter().enumerate() {
                    if k > 0 {
                        let l = format!("{}{l}", " ".repeat(f.text + 3 + col));
                        out.push(Line::styled(l, grey));
                        continue;
                    }
                    let Some(last) = out.lines.last_mut() else {
                        continue;
                    };
                    // Left of the key, which is at the end of the line already.
                    let mut tail = Vec::new();
                    if key {
                        tail = last.spans.split_off(last.spans.len() - right.len() - 1);
                    }
                    let text = format!("{}{l}", " ".repeat(col - used));
                    last.spans.push(Span::styled(text, grey));
                    if !tail.is_empty() {
                        out.right_align(right.clone(), f.edge);
                    }
                }
            } else {
                for l in wrap(about, text_w.saturating_sub(3).max(8)) {
                    let l = format!("{}{l}", " ".repeat(f.text + 3));
                    out.push(Line::styled(l, grey));
                }
            }
        }
    }
}

/// What an answer does, a dot between the pieces ([`super::asks::Asks::pieces`]): amber what it does
/// for sure, grey what only comes up.
pub(super) fn act_spans(pieces: Vec<(String, bool)>) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for (text, amber) in pieces {
        if !out.is_empty() {
            out.push(Span::styled(" · ", Style::new().fg(GREY)));
        }
        let color = if amber { AMBER } else { GREY };
        out.push(Span::styled(text, Style::new().fg(color)));
    }
    out
}

/// `spans` in lines of `width`, broken at spaces: nothing is cut.
pub(super) fn wrap_spans(spans: Vec<Span<'static>>, width: usize) -> Vec<Vec<Span<'static>>> {
    let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
    let mut left = spans.into_iter().flat_map(|s| {
        let style = s.style;
        let all: Vec<char> = s.content.chars().collect();
        all.into_iter().map(move |c| (c, style))
    });
    let style_line = |l: String| {
        let mut row: Vec<Span<'static>> = Vec::new();
        for c in l.chars() {
            // Past the spaces a line was broken at.
            let Some((_, style)) = left.find(|(had, _)| *had == c) else {
                break;
            };
            match row.last_mut().filter(|s| s.style == style) {
                Some(s) => s.content.to_mut().push(c),
                None => row.push(Span::styled(c.to_string(), style)),
            }
        }
        row
    };
    wrap(&text, width).into_iter().map(style_line).collect()
}

/// `why`, after its label (nothing where it is empty).
pub(super) fn why_lines(out: &mut CardLines, why: &str, indent: usize, text: usize, room: usize) {
    if why.is_empty() {
        return;
    }
    let grey = Style::new().fg(GREY);
    let lines = wrap(why, room);
    let more = lines.len() > WHY;
    for (n, l) in lines.into_iter().take(WHY).enumerate() {
        let l = if more && n + 1 == WHY {
            clip(&format!("{l} and more"), room.min(l.chars().count() + 1))
        } else {
            l
        };
        let lead = pad(if n == 0 { "Why" } else { "" }, text - indent);
        out.push(Line::styled(
            format!("{}{lead}{l}", " ".repeat(indent)),
            grey,
        ));
    }
}

/// What stands for the facts after the first `shown`, `+3 more, 1 blocked` (`+4 facts` where none
/// shows): a blocked one never goes without being told of. None when all of them show.
fn more_facts(facts: &[(&'static str, String)], shown: usize) -> Option<String> {
    let left = facts.get(shown..).filter(|l| !l.is_empty())?;
    let blocked = left.iter().filter(|(l, _)| *l == brief::BLOCKED).count();
    let what = match (shown, left.len()) {
        (0, 1) => "fact",
        (0, _) => "facts",
        _ => "more",
    };
    let more = format!("+{} {what}", left.len());
    Some(match blocked {
        0 => more,
        n => format!("{more}, {n} blocked"),
    })
}

/// What a decision needs, in the line under its title: the labels of several questions, else the
/// judge's or the rule's sentence without the answers that are listed below. None when `title`
/// says all of it.
pub(super) fn needs_line(b: &Brief, title: &str) -> Option<String> {
    if matches!(b.rec, Rec::Parts) {
        let labels: Vec<String> = b.parts.iter().map(|p| one_line(&p.label)).collect();
        let all = labels.iter().all(|l| !l.is_empty());
        return Some(if all {
            labels.join(" · ")
        } else {
            format!("Answer the {} questions.", b.parts.len())
        });
    }
    let needs = one_line(without_options(&b.needs));
    let bare = |t: &str| t.trim_end_matches('.').to_lowercase();
    (!needs.is_empty() && bare(&needs) != bare(title)).then_some(needs)
}

/// The title of a decision whose brief names no topic, from the sentence `text`: all of it when
/// it is short, else its first clause, cut at a word where that is long too.
pub(super) fn first_clause(text: &str) -> String {
    let text = one_line(text);
    if text.chars().count() <= WHOLE {
        return text;
    }
    let ends = [", ", ": ", "; ", " — ", ". ", "? "]
        .iter()
        .filter_map(|m| {
            text.match_indices(m)
                .map(|(at, _)| at)
                .find(|at| text[..*at].chars().count() >= 8)
        })
        .min();
    clip(&text[..ends.unwrap_or(text.len())], TITLE)
}

/// How many characters every one of `answers` opens with, up to the end of a clause: two words
/// or more, with something of its own after it in each. 0: nothing worth greying.
fn shared_opening(answers: &[String]) -> usize {
    let Some((first, rest)) = answers.split_first().filter(|(_, r)| !r.is_empty()) else {
        return 0;
    };
    let mut same = first.len();
    for a in rest {
        let n = first
            .char_indices()
            .zip(a.chars())
            .find(|((_, x), y)| x != y)
            .map_or(first.len().min(a.len()), |((at, _), _)| at);
        same = same.min(n);
    }
    let end = [". ", "; ", ": ", ", "]
        .iter()
        .filter_map(|m| first[..same].rfind(m).map(|at| at + m.len()))
        .max()
        .unwrap_or(0);
    let words = first[..end].split_whitespace().count();
    let own = answers.iter().all(|a| !a[end..].trim().is_empty());
    if words >= 2 && own {
        first[..end].chars().count()
    } else {
        0
    }
}

/// An answer in lines of `width`: a long one of several sentences has each on lines of its own.
fn answer_wrap(text: &str, width: usize) -> Vec<String> {
    let whole = wrap(text, width);
    if whole.len() <= 2 {
        return whole;
    }
    brief::sentences(text)
        .iter()
        .flat_map(|s| wrap(s, width))
        .collect()
}

/// A question without the options the server lists after it, `Which plan? (The first · Both)`:
/// they are the answers.
pub(super) fn without_options(text: &str) -> &str {
    let t = text.trim_end();
    if !t.ends_with(')') {
        return text;
    }
    let mut deep = 0;
    for (at, c) in t.char_indices().rev() {
        match c {
            ')' => deep += 1,
            '(' => deep -= 1,
            _ => {}
        }
        if deep == 0 {
            let asked = t[..at].trim_end();
            return if t[at..].contains(" · ") && !asked.is_empty() {
                asked
            } else {
                text
            };
        }
    }
    text
}

/// `text` wrapped at `width`, narrower when that would leave a single word on the last line.
pub(super) fn wrap_even(text: &str, width: usize) -> Vec<String> {
    let alone = |l: &[String]| l.len() > 1 && l.last().is_some_and(|l| !l.trim().contains(' '));
    let whole = wrap(text, width);
    if !alone(&whole) {
        return whole;
    }
    (width / 2..width)
        .rev()
        .map(|w| wrap(text, w.max(8)))
        .find(|l| !alone(l) && l.len() == whole.len())
        .unwrap_or(whole)
}
