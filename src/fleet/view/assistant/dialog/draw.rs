//! How a decision's dialog is drawn: what the session said above it, then the tool's own shape,
//! with a column for the assistant's choice, a row with its reason and one with the keys.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::asks::{cut_cols, NAME_MOST};
use super::super::block::{act_spans, wrap_spans, Fit, Frame};
use super::super::brief::{told, Brief};
use super::super::first::Stage;
use super::super::home::{clip, ends};
use super::super::page::{page_frame, SIDE_FROM};
use super::super::reply::CHANGED;
use super::super::rich::{note_row, CardLines, Linker, Names, Row};
use super::super::{clock, message_lines, one_line, wrap, AItem, App, Open, Reads};
use super::about::{about, lines, About, Asks, ASK_MOST};
use super::job::{in_message, opens_at, passage};
use super::{is_job, rests_on, Fill, Slot, Tab, MARK, OWN};
use crate::config::Level;
use crate::fleet::guess;
use crate::fleet::proto::{DialogQuestion, ItemBrief, OptionMeans, Whose};
use crate::fleet::view::model::pad;
use crate::fleet::view::ui::{AMBER, GREEN, GREY, LAVENDER};

/// The assistant's own colour, used for its choice alone.
const MINE: Color = Color::Rgb(0x56, 0xd6, 0xc2);

/// Where an option's number starts, after the pointer and the mark; and its label.
const NUMBER: usize = 4;
const LABEL: usize = NUMBER + 3;
const BOX: usize = 4;
/// The most rows of the owner's words that show where they are written.
const WORDS_MOST: usize = 6;

/// How many columns a row of what is written at `slot` holds.
pub(in crate::fleet::view::assistant) fn typing_room(
    slot: &Slot,
    card: bool,
    width: usize,
) -> usize {
    let indent = if card { 1 } else { super::super::page::INDENT };
    let edge = width.saturating_sub(1);
    let at = indent + label_at(&slot.q) + if slot.is_note() { "Note: ".len() } else { 0 };
    edge.saturating_sub(at + 1).max(8)
}

fn label_at(q: &DialogQuestion) -> usize {
    LABEL + if q.multi_select { BOX } else { 0 }
}

/// All that the dialog `f` of `i` says.
fn texts<'a>(i: &'a AItem, f: &'a Fill) -> impl Iterator<Item = &'a str> {
    let said = i.asked.as_deref().map(|a| a.text.as_str());
    let all = f.of.iter().flat_map(|s| super::words_of(&s.q));
    said.into_iter().chain(all)
}

/// A number for people: "1-3", or "1".
fn span_of(n: usize) -> String {
    match n {
        1 => "1".into(),
        n => format!("1-{n}"),
    }
}

/// What stands after the header: whose words the dialog is in.
fn whose_words(f: &Fill) -> &'static str {
    if f.item.later.is_some() {
        return "my question, its option";
    }
    let mine = f.of.iter().any(|s| {
        let asks = |o: &crate::fleet::proto::DialogOption| o.means == Some(OptionMeans::Ask);
        s.q.options.iter().any(asks)
    });
    // The least of them that is the session's own is said for all.
    let least = f.of.iter().map(|s| s.q.whose).max_by_key(|w| match w {
        Whose::Its => 0,
        Whose::ItsList => 1,
        Whose::MyOptions => 2,
        Whose::MyWording => 3,
        Whose::NothingAsked => 4,
    });
    match least {
        Some(Whose::Its) if mine => "its question, its options, one of mine",
        // Only its sentence, and nothing to pick.
        Some(Whose::Its) if f.of.iter().all(|s| s.q.options.is_empty()) => "its question",
        None | Some(Whose::Its) => "",
        Some(Whose::ItsList) => "its question and its list",
        Some(Whose::MyOptions) => "its question, my options",
        Some(Whose::MyWording) => "my wording of its question, my options",
        Some(Whose::NothingAsked) if is_job(&f.item) => "my question and options",
        Some(Whose::NothingAsked) => "it asked nothing; my question and options",
    }
}

/// A question in white, what follows it in grey, and how much is missing where it stood.
fn asked_rows(out: &mut CardLines, ask: &Asks, fr: &Frame) {
    let grey = Style::new().fg(GREY);
    let lead = || Span::raw(" ".repeat(fr.indent));
    let mark = |out: &mut CardLines, text: String| {
        out.push(Line::from(vec![lead(), Span::styled(text, grey)]));
    };
    if ask.above > 0 {
        mark(out, format!("… {} before this", lines(ask.above)));
    }
    let rows = |out: &mut CardLines, of: &[super::about::Row], style: Style| {
        for (mark, words) in of {
            out.rich(
                vec![lead(), Span::styled(mark.clone(), style)],
                words.clone(),
                style,
            );
        }
    };
    rows(out, &ask.ask, Style::new());
    let from = out.len();
    rows(out, &ask.after, grey);
    out.plain_links(from);
    if ask.under > 0 {
        mark(
            out,
            format!(
                "… goes on: {} more line{}",
                ask.under,
                if ask.under == 1 { "" } else { "s" }
            ),
        );
    }
}

/// Where all of what the session said is: `of` lines, or 0 where another count stands beside it.
fn more_text(f: &Fill, of: usize) -> String {
    match of {
        // `→` is the question there.
        _ if f.tab == Tab::Job => "all on the card".to_owned(),
        0..=3 => "→ all of it".to_owned(),
        n => format!("→ all {n} lines"),
    }
}

impl App {
    /// What the owner reads of the question that `f` of `i` shows before an answer to it goes.
    pub(in crate::fleet::view::assistant) fn dialog_asked(&self, i: &AItem, f: &Fill) -> String {
        about(i, f, self.width as usize >= SIDE_FROM).asked()
    }

    /// Decision `i` as its dialog. `right`: what goes at the right of its title. `waits`: `enter`
    /// does nothing yet.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::fleet::view::assistant) fn dialog_block(
        &self,
        i: &AItem,
        title: &str,
        b: &Brief,
        f: &Fill,
        right: Vec<Span<'static>>,
        fr: &Frame,
        waits: bool,
    ) -> CardLines {
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let mut out = CardLines::default();
        let right = match f.changed {
            true => vec![Span::styled(CHANGED, Style::new().fg(AMBER))],
            false => right,
        };
        let taken: usize = right.iter().map(Span::width).sum();
        let room = fr.edge.saturating_sub(taken + fr.lead.width() + 2);
        out.push(ends(
            vec![fr.lead.clone(), Span::styled(clip(title, room), bold)],
            right,
            fr.edge,
        ));
        let open = self.assistant_open_of(i);
        let (target, asked_in) = self.item_target(i);
        let linker = Linker {
            target: target.as_ref(),
            asked_in,
            prs: open.as_ref().map_or(&[], Open::prs),
            repo: crate::fleet::looks::repo_of(&i.project),
            looks: &i.looks,
            names: None,
            of: Some(i),
        };
        let plain = linker;
        // What the dialog says itself has a long path on one row. The card has room for all of it.
        let names = Names::of(texts(i, f), self.dialog_news(i, f));
        let linker = Linker {
            names: (!fr.full).then_some(&names),
            ..plain
        };
        let beside = self.width as usize >= SIDE_FROM;
        let mut about = about(i, f, beside);
        let room = fr.edge.saturating_sub(fr.indent).max(8);
        let most = match fr.full {
            true => (usize::MAX, usize::MAX),
            false => (fr.fit.ask, fr.fit.after),
        };
        let ask = about.asks(linker, room, most);
        if ask.cut() {
            // How much is missing stands beside it.
            (about.more, about.of) = (true, 0);
        }
        self.dialog_context(&mut out, i, b, f, (plain, linker), &about, fr);
        // With no row of it here that is said beside what is asked.
        let some = about.more || !about.is_empty();
        let here = fr.fit.said > 0 && !about.is_empty();
        let more = (some && !here && !fr.full && !is_job(i)).then(|| more_text(f, about.of));
        let gap = |out: &mut CardLines| {
            if fr.fit.gap {
                out.push(Line::raw(""));
            }
        };
        gap(&mut out);
        if f.past {
            self.dialog_was(
                &mut out,
                i,
                (title, b),
                f,
                (plain, linker),
                (&ask, more),
                fr,
            );
            return out;
        }
        self.dialog_title(&mut out, f, more, fr);
        let job = out.len();
        if !f.job || f.tab == Tab::Job {
            self.dialog_job(&mut out, i, title, plain, fr);
        }
        // On a tab of its own the steps scroll: this stays with the keys.
        let elsewhere = out.len();
        if !f.job {
            self.dialog_elsewhere(&mut out, i, f, fr);
        }
        let stays = fr.full && out.len() > elsewhere;
        gap(&mut out);
        let from = out.len();
        match f.slot() {
            Some(s) => {
                let writing = self
                    .assistant
                    .dialog_writes()
                    .is_some_and(|(id, _)| id == i.id);
                self.dialog_question(&mut out, s, (writing, f.asleep), linker, fr, |out| {
                    self.dialog_asks_it(out, &about, &ask, plain, fr);
                });
                // The card scrolls, too: it stays with the question there.
                // That no steps were found says nothing without the job.
                let first = if out.steps.is_empty() { job } else { elsewhere };
                if let Some((from, _)) = out.head.as_mut().filter(|_| stays) {
                    *from = first;
                }
                self.dialog_advice(&mut out, i, s, linker, fr);
            }
            None if f.tab == Tab::Job => out.keep = Some((0, 1)),
            None => self.dialog_submit(&mut out, i, f, linker, fr),
        }
        self.dialog_aside(&mut out, f, fr);
        self.image_links(&mut out, from, i.id);
        let first = out.keep.map_or(from, |(at, _)| at);
        if fr.fit.gap {
            out.push(Line::raw(""));
        }
        let hint = out.len();
        if f.tab == Tab::Job {
            self.dialog_elsewhere(&mut out, i, f, fr);
        }
        self.dialog_hint(&mut out, i, f, fr, waits);
        out.pinned.push((hint, out.len()));
        out.keep = Some((first, out.len()));
        let must = out.must.iter().flat_map(|(from, end)| *from..*end);
        for (n, l) in must.collect::<Vec<_>>().into_iter().enumerate() {
            note_row(&mut out.lines[l], Row::Must(n));
        }
        for (n, l) in out.lines[hint..].iter_mut().enumerate() {
            note_row(l, Row::Does(n));
        }
        out
    }

    /// What the session said before it asked, what there is to look at, and what happened since.
    #[allow(clippy::too_many_arguments)]
    fn dialog_context(
        &self,
        out: &mut CardLines,
        i: &AItem,
        b: &Brief,
        f: &Fill,
        (plain, linker): (Linker, Linker),
        about: &About,
        fr: &Frame,
    ) {
        let grey = Style::new().fg(GREY);
        let text_w = fr.edge.saturating_sub(fr.text).max(8);
        let label = |l: &str| {
            let l = pad(l, fr.text - fr.indent);
            Span::styled(format!("{}{l}", " ".repeat(fr.indent)), grey)
        };
        let nothing = f.of.iter().all(|s| s.q.whose == Whose::NothingAsked);
        let since = i.since.as_ref().filter(|s| s.messages > 0 || s.yours > 0);
        let head = match (nothing, since.is_some()) {
            (true, _) => "It says",
            _ if f.past => "It asked",
            (_, true) => "It asked",
            _ => "It asks",
        };
        let asked = i.asked.as_deref();
        let times = asked.filter(|a| a.times > 1).and_then(|a| {
            let first = clock(a.first_at?);
            Some(match a.times {
                2 => format!("twice, first at {first}"),
                n => format!("{n} times, first at {first}"),
            })
        });
        let missing = match self.assistant.reads(i) {
            _ if f.past => None,
            Reads::Here => None,
            Reads::Waits => Some("reading its message…"),
            Reads::Failed => Some("couldn't read its message: o opens the session"),
        };
        if let Some(why) = missing {
            let why = cut_cols(why, text_w);
            out.push(Line::from(vec![label(head), Span::styled(why, grey)]));
        }
        if fr.full {
            self.dialog_said(out, i, (head, times.clone()), about.upto, plain, fr);
            let said = asked.map_or("", |a| &a.text[..about.upto.unwrap_or(a.text.len())]);
            let before = f.slot().map(|s| super::about::asked_as(i, &s.q).before);
            let before = before.filter(|b| !b.is_empty() && !said.contains(b.as_str()));
            if let Some(before) = before {
                match said.trim().is_empty() {
                    true => out.push(Line::from(vec![label(head)])),
                    false => out.push(Line::raw("")),
                }
                message_lines(out, &before, fr.edge.saturating_sub(1), linker);
            }
        }
        let rows = fr.fit.said;
        if rows > 0 && !about.is_empty() && !fr.full {
            let all = about.all(linker, text_w, rows);
            let cut = about.more || all.is_none();
            // How many are missing stands beside it.
            let of = if all.is_none() && !is_job(i) {
                0
            } else {
                about.of
            };
            let mut more: Vec<String> = times.into_iter().collect();
            more.extend(cut.then(|| more_text(f, of)));
            let room = |more: &[String]| match more.is_empty() {
                true => text_w,
                false => text_w.saturating_sub(more.join(" · ").width() + 2).max(8),
            };
            let all = match more.is_empty() {
                true => all,
                false => about.all(linker, room(&more), rows),
            };
            if all.is_none() && !cut {
                more.push(more_text(f, about.of));
            }
            let room = room(&more);
            let (above, shown) = match (all, super::is_job(i)) {
                (Some(all), _) => (None, all),
                // A job is read from why it is one.
                (None, true) => (None, about.first(linker, room, rows)),
                (None, false) => {
                    let (above, shown) = about.last(linker, text_w, rows);
                    (Some(above), shown)
                }
            };
            let more = more.join(" · ");
            let from = out.len();
            // What is missing is said where it stood.
            let mark = above.map(|n| match n {
                0 => String::new(),
                n => format!("… {} before this", lines(n)),
            });
            let rows = (mark.iter()).map(|m| (vec![Span::styled(m.clone(), grey)], Vec::new()));
            let shown = shown.into_iter();
            let shown = shown.map(|(lead, words)| (vec![Span::styled(lead, grey)], words));
            for (n, (lead, words)) in rows.chain(shown).enumerate() {
                let first = n == 0 && missing.is_none();
                let head = label(if first { head } else { "" });
                out.rich([vec![head], lead].concat(), words, grey);
                if n == 0 && !more.is_empty() {
                    out.right_align(vec![Span::styled(more.clone(), grey)], fr.edge);
                }
            }
            out.plain_links(from);
            out.about = out.len() - from - usize::from(above.is_some());
        }
        if f.tab == Tab::Job {
            return;
        }
        let job = i.brief.as_deref().filter(|b| b.job == Some(true));
        // What a job names is on its own rows.
        let named = |l: &crate::fleet::looks::Look| {
            job.is_some_and(|b| {
                let steps = b.todo.iter().map(|s| &s.link);
                let steps = steps.chain(b.passages.iter().map(|p| &p.link));
                let mut links = steps.chain(b.also.iter().map(|a| &a.link)).flatten();
                let there = b.job_where.as_ref().is_some_and(|w| w.target == l.target);
                there || links.any(|t| *t == l.target)
            })
        };
        if job.is_none() || !i.looks.iter().all(named) {
            self.look_row(out, i, b, fr);
        }
        if let Some(s) = since.filter(|_| fr.fit.since > 0) {
            let count = match (s.messages, s.at_least) {
                (1, false) => "1 message".to_owned(),
                (n, false) => format!("{n} messages"),
                (n, true) => format!("{n} messages or more"),
            };
            let about = i.brief.as_deref().and_then(|b| b.yours_about.as_deref());
            let yours = match (s.yours, about) {
                (0, _) => "none from you".to_owned(),
                (n, Some(a)) => format!("{n} from you about {}", one_line(a)),
                (n, None) => format!("{n} from you"),
            };
            let went = i.brief.as_deref().and_then(|b| b.since.as_deref());
            let newest = s.newest.as_deref().map(|n| format!("the newest: {n}"));
            let went = went.map(str::to_owned).or(newest);
            let stopped = s
                .stopped_at
                .map(|at| format!(", then stopped at {}", clock(at)));
            let text = format!(
                "{count}, {yours}{}{}",
                went.map_or_else(String::new, |w| format!(" · {}", one_line(&w))),
                stopped.unwrap_or_default()
            );
            let most = (!fr.full).then_some(fr.fit.since);
            let next = vec![Span::raw(" ".repeat(fr.text))];
            out.wrapped(vec![label("Since")], next, &text, plain, text_w, most, grey);
        }
        let owed = self.owed(i).filter(|o| o.stage != Stage::Offered);
        if let Some(o) = owed.filter(|o| o.stage != Stage::Barred) {
            let at =
                o.at.map(|at| format!("at {} ", clock(at)))
                    .unwrap_or_default();
            let what = crate::fleet::ask::listed(&o.missing);
            let (how, style) = match o.stage {
                Stage::Answered => ("it answered: look at that first", Style::new().fg(AMBER)),
                Stage::Unanswered => ("no answer", grey),
                _ => ("waiting for that", grey),
            };
            let text = cut_cols(&format!("{at}for {what} · {how}"), text_w);
            out.push(Line::from(vec![label("Asked"), Span::styled(text, style)]));
        }
        for (l, text) in told(b)
            .into_iter()
            .filter(|(l, _)| *l == "Blocked" && fr.fit.facts > 0 && (job.is_none() || fr.full))
        {
            let next = vec![Span::raw(" ".repeat(fr.text))];
            let most = (!fr.full).then_some(1);
            let white = Style::new();
            out.wrapped(vec![label(l)], next, &text, plain, text_w, most, white);
        }
    }

    /// All of what it said, on the card, `upto` its question, which is under it; or with that amber in it.
    fn dialog_said(
        &self,
        out: &mut CardLines,
        i: &AItem,
        (head, times): (&str, Option<String>),
        upto: Option<usize>,
        linker: Linker,
        fr: &Frame,
    ) {
        let grey = Style::new().fg(GREY);
        let asked = i.asked.as_deref();
        let Some(asked) = asked.filter(|a| !a.text.trim().is_empty()) else {
            return;
        };
        if upto.is_some_and(|n| asked.text[..n].trim().is_empty()) {
            return;
        }
        let lead = " ".repeat(fr.indent);
        out.push(Line::styled(format!("{lead}{head}"), grey));
        let at = asked.at.map(clock);
        let right: Vec<String> = at.into_iter().chain(times).collect();
        out.right_align(vec![Span::styled(right.join(" · "), grey)], fr.edge);
        let from = out.len();
        let room = fr.edge.saturating_sub(1);
        let steps = super::job::job_of(i).and_then(|b| Some((b, in_message(b, &asked.text)?)));
        match steps {
            // The steps of a job are marked where they stand.
            Some((b, (_, at, p))) => {
                let (before, after) = (&asked.text[..at.start], &asked.text[at.end..]);
                message_lines(out, before, room, linker);
                if !before.trim().is_empty() {
                    out.push(Line::raw(""));
                }
                let lead = passage(out, &p, &b.todo, linker, (fr.indent, fr.edge));
                opens_at(out, from - 1, lead);
                if !after.trim().is_empty() {
                    out.push(Line::raw(""));
                }
                message_lines(out, after, room, linker);
            }
            None => {
                let upto = upto.unwrap_or(asked.text.len());
                message_lines(out, &asked.text[..upto], room, linker);
            }
        }
        let quote = asked.quote.as_deref().map(guess::plain).unwrap_or_default();
        for l in out.lines.iter_mut().skip(from) {
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            let text = text.trim();
            if text.width() > 3 && quote.contains(text) {
                for s in &mut l.spans {
                    s.style = s.style.fg(AMBER);
                }
            }
        }
        if asked.more > 0 {
            let text = format!("{lead}… and more: o opens the session");
            out.push(Line::styled(text, grey));
        }
    }

    /// A dialog that is no longer open: what was asked, with what was given ticked, and the owner's
    /// words, which now go to its session at most. No option has a number, as no key picks it.
    #[allow(clippy::too_many_arguments)]
    fn dialog_was(
        &self,
        out: &mut CardLines,
        i: &AItem,
        (title, b): (&str, &Brief),
        f: &Fill,
        (plain, linker): (Linker, Linker),
        (ask, more): (&Asks, Option<String>),
        fr: &Frame,
    ) {
        let grey = Style::new().fg(GREY);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let lead = || vec![Span::raw(" ".repeat(fr.indent))];
        let room = fr.edge.saturating_sub(fr.indent).max(8);
        let what = match &f.of[..] {
            [s] => s.header(),
            of => format!("{} questions", of.len()),
        };
        let mut head = lead();
        head.extend([
            Span::styled("Ask", bold),
            Span::styled(" · ", grey),
            Span::styled(
                cut_cols(
                    &what,
                    room.saturating_sub(6 + 2 + more.as_ref().map_or(0, |m| m.width())),
                ),
                bold,
            ),
        ]);
        out.push(Line::from(head));
        if let Some(more) = more {
            out.right_align(vec![Span::styled(more, grey)], fr.edge);
        }
        // Its steps are on the card.
        if fr.full {
            self.dialog_job(out, i, title, plain, fr);
        }
        let tick = |on: bool| match on {
            true => Span::styled("✔ ", Style::new().fg(GREEN)),
            false => Span::raw("  "),
        };
        for s in &f.of {
            if f.several() {
                let one = Fill {
                    of: vec![s.clone()],
                    ..f.clone()
                };
                let most = if fr.full { usize::MAX } else { ASK_MOST };
                let ask = about(i, &one, true).asks(linker, room, (most, 0));
                asked_rows(out, &ask, fr);
            } else {
                asked_rows(out, ask, fr);
            }
            let (picked, marked) = (s.picked(), s.marked());
            // Of several, the page has only what was given.
            let all = fr.full || !f.several();
            if !all {
                let given: Vec<String> = (picked.iter())
                    .map(|n| one_line(&s.q.options[*n].label))
                    .chain(s.own_words().map(one_line))
                    .collect();
                if !given.is_empty() {
                    let row = [lead(), vec![tick(true)]].concat();
                    let next = vec![Span::raw(" ".repeat(fr.indent + 2))];
                    let text = given.join(", ");
                    let room = room.saturating_sub(2).max(8);
                    out.wrapped(row, next, &text, linker, room, None, grey);
                }
                continue;
            }
            for (n, o) in s.q.options.iter().enumerate() {
                let mark = match marked.contains(&n) {
                    true => Span::styled(format!("{MARK} "), mine()),
                    false => Span::raw("  "),
                };
                let row = [lead(), vec![tick(picked.contains(&n)), mark]].concat();
                let next = || vec![Span::raw(" ".repeat(fr.indent + 4))];
                let room = room.saturating_sub(4).max(8);
                let label = one_line(&o.label);
                out.wrapped(row, next(), &label, linker, room, None, grey);
                let about = o.description.as_deref().filter(|_| fr.full);
                if let Some(d) = about.filter(|d| !d.trim().is_empty()) {
                    out.wrapped(next(), next(), &one_line(d), linker, room, None, grey);
                }
            }
        }
        if fr.fit.gap {
            out.push(Line::raw(""));
        }
        self.kept_words(out, i, b, fr);
    }

    /// `Ask · Guests`, or a tab for each question.
    /// `more`: what stands at its right.
    fn dialog_title(&self, out: &mut CardLines, f: &Fill, more: Option<String>, fr: &Frame) {
        let grey = Style::new().fg(GREY);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let whose = whose_words(f);
        let mut spans = vec![Span::raw(" ".repeat(fr.indent)), Span::styled("Ask", bold)];
        if !f.several() && !f.job {
            // One that was made here has none.
            let named = f.of.first().filter(|s| !s.q.header.trim().is_empty());
            if let Some(s) = named {
                spans.push(Span::styled(" · ", grey));
                spans.push(Span::styled(s.header(), bold));
            }
        } else {
            let narrow = {
                let tabs = f.of.iter().map(|s| s.header().width() + 5);
                fr.indent + 5 + tabs.sum::<usize>() + 8 > fr.edge
            };
            let chip = Style::new().add_modifier(Modifier::REVERSED);
            let tab = |text: String, on: bool| {
                Span::styled(format!(" {text} "), if on { chip } else { Style::new() })
            };
            let tick = |s: &Slot| if s.answered() { " ✔" } else { "" };
            if narrow {
                let of = f.of.len();
                spans.push(Span::styled(
                    match f.tab {
                        Tab::Job => " Job".to_owned(),
                        Tab::Question(n) => {
                            format!(
                                " {} of {of} · {}{}",
                                n + 1,
                                f.of[n].header(),
                                tick(&f.of[n])
                            )
                        }
                        Tab::Submit => format!(" {of} questions · Submit"),
                    },
                    bold,
                ));
            } else {
                spans.push(Span::raw(" "));
                if f.job {
                    spans.push(tab("Job".into(), f.tab == Tab::Job));
                    spans.push(Span::raw(" "));
                }
                for (n, s) in f.of.iter().enumerate() {
                    let on = f.tab == Tab::Question(n);
                    let name = Span::styled(
                        format!(" {}", s.header()),
                        if on { chip } else { Style::new() },
                    );
                    let green = if on { chip } else { Style::new().fg(GREEN) };
                    spans.push(name);
                    spans.push(Span::styled(tick(s), green));
                    spans.push(Span::styled(" ", if on { chip } else { Style::new() }));
                    spans.push(Span::raw(" "));
                }
                if f.several() {
                    spans.push(tab("Submit".into(), f.tab == Tab::Submit));
                }
            }
        }
        if !whose.is_empty() && f.tab != Tab::Job {
            let used: usize = spans.iter().map(Span::width).sum();
            let taken = more.as_ref().map_or(0, |m| m.width() + 2);
            let room = fr.edge.saturating_sub(used + 3 + taken);
            if room > 12 {
                let whose = cut_cols(whose, room);
                spans.push(Span::styled(format!(" · {whose}"), grey));
            }
        }
        out.push(Line::from(spans));
        if let Some(more) = more {
            out.right_align(vec![Span::styled(more, grey)], fr.edge);
        }
    }

    /// Whether the job of `i` and its question need a tab each: they don't fit the page together.
    pub(super) fn job_apart(&self, i: &AItem, f: &Fill) -> bool {
        let steps = |b: &ItemBrief| b.job == Some(true) && !b.todo.is_empty();
        if !i.brief.as_deref().is_some_and(steps) {
            return false;
        }
        // The card scrolls.
        if self.assistant.card.as_ref().is_some_and(|c| c.full) || self.page < 2 {
            return false;
        }
        let Some((width, rows)) = self.page_space() else {
            return false;
        };
        let mut one = f.clone();
        one.job = false;
        if one.tab == Tab::Job {
            one.tab = Tab::Question(0);
        }
        let said = self.least_said(i, self.page + 1);
        let frame = page_frame(width, Fit { said, ..Fit::LEAST });
        let b = self.assistant_brief_of(i, None, self.wall_ms());
        let drawn = self.dialog_block(i, "", &b, &one, Vec::new(), &frame, false);
        drawn.len() > rows
    }

    /// The question, and what follows it.
    fn dialog_asks_it(
        &self,
        out: &mut CardLines,
        about: &About,
        ask: &Asks,
        linker: Linker,
        fr: &Frame,
    ) {
        let from = out.len();
        // Those that are not here have their numbers too.
        let first = ask.above;
        out.reads = first + ask.ask.len() + ask.after.len() + ask.under;
        let only = Asks {
            above: ask.above,
            ask: ask.ask.clone(),
            ..Asks::default()
        };
        if !fr.full {
            asked_rows(out, ask, fr);
            let under = ask.after.len() + usize::from(ask.under > 0);
            out.head = Some((from, out.len() - under));
            let at = from + usize::from(ask.above > 0);
            let here = ask.ask.len() + ask.after.len();
            for (n, l) in out.lines[at..].iter_mut().take(here).enumerate() {
                note_row(l, Row::Read(first + n));
            }
        } else {
            asked_rows(out, &only, fr);
            // Of a long one its end is enough beside the options.
            out.head_ends = out.len() - from > ASK_MOST;
            out.head = Some((from.max(out.len().saturating_sub(ASK_MOST)), out.len()));
            // As the message above it is.
            let at = out.len();
            message_lines(out, &about.follows, fr.edge.saturating_sub(1), linker);
            for s in out.lines.iter_mut().skip(at).flat_map(|l| &mut l.spans) {
                s.style = s.style.fg(GREY);
            }
            out.plain_links(at);
            out.reads = out.len() - from;
            for (n, l) in out.lines[from..].iter_mut().enumerate() {
                note_row(l, Row::Read(n));
            }
        }
        out.asked = Some((from, out.len()));
    }

    /// A question with its options, as the tool draws them, after what `asked` draws.
    fn dialog_question(
        &self,
        out: &mut CardLines,
        s: &Slot,
        (writing, asleep): (bool, bool),
        linker: Linker,
        fr: &Frame,
        asked: impl Fn(&mut CardLines),
    ) {
        let grey = Style::new().fg(GREY);
        let blue = Style::new().fg(LAVENDER);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        asked(out);
        let marked = s.marked();
        let goes = s.picked();
        let at = fr.indent + label_at(&s.q);
        let room = fr.edge.saturating_sub(at).max(8);
        let start = |n: usize, ticked: bool| {
            let on = s.at == Some(n);
            let mine = marked.contains(&n);
            let pointer = if on && asleep { grey } else { blue };
            let mut row = vec![
                Span::raw(" ".repeat(fr.indent)),
                Span::styled(if on { "❯" } else { " " }, pointer),
                match mine {
                    true => Span::styled(format!(" {MARK} "), chip()),
                    false => Span::raw("   "),
                },
            ];
            let style = match on {
                true => pointer,
                false => Style::new(),
            };
            row.push(Span::styled(format!("{}. ", n + 1), style));
            if s.q.multi_select {
                row.push(Span::styled("[", style));
                row.push(match ticked {
                    true => Span::styled("✔", Style::new().fg(GREEN)),
                    false => Span::raw(" "),
                });
                row.push(Span::styled("] ", style));
            }
            let label = match (on, mine) {
                (true, true) => pointer.patch(bold),
                (true, false) => pointer,
                (false, true) => bold.fg(MINE),
                (false, false) => Style::new(),
            };
            (row, label)
        };
        let next = || vec![Span::raw(" ".repeat(at))];
        for (n, o) in s.q.options.iter().enumerate() {
            let from = out.len();
            let ticked = s.boxes.get(n).copied().unwrap_or_default();
            let (row, style) = start(n, ticked);
            out.wrapped(row, next(), &one_line(&o.label), linker, room, None, style);
            if goes.contains(&n) {
                out.must.push((from, out.len()));
            }
            let on = s.at == Some(n);
            let about = o
                .description
                .as_deref()
                .filter(|_| fr.fit.about || (on && fr.fit.here));
            if let Some(d) = about.filter(|d| !d.trim().is_empty()) {
                let short = !fr.fit.about || (!on && !fr.fit.told);
                let most = (short && !fr.full).then_some(1);
                out.wrapped(next(), next(), &one_line(d), linker, room, most, grey);
            }
            if on {
                out.keep = Some((from, out.len()));
            }
        }
        let own = s.own();
        let from = out.len();
        let on = s.at == Some(own);
        let words = s.typed().is_some() || writing;
        let (mut row, style) = start(own, s.q.multi_select && s.own_words().is_some());
        let mut col = at;
        if words && s.is_note() {
            row.push(Span::styled("Note: ", grey));
            col += "Note: ".len();
        }
        if !words {
            row.push(Span::styled(OWN, if on { style } else { grey }));
            out.push(Line::from(row));
        } else {
            // Words that would not go as they stand are grey.
            let live = writing || s.own_words().is_some() || s.note().is_some();
            let style = if live && !asleep { Style::new() } else { grey };
            typed(out, row, col, s, writing, style, fr.edge);
            if s.own_words().is_some() || s.note().is_some() {
                out.must.push((from, out.len()));
            }
        }
        if on || writing {
            out.keep = Some((from, out.len()));
        }
    }

    /// The assistant's reason, in its voice; or why it has no pick.
    fn dialog_advice(&self, out: &mut CardLines, i: &AItem, s: &Slot, linker: Linker, fr: &Frame) {
        let grey = Style::new().fg(GREY);
        let mut lead = vec![Span::raw(" ".repeat(fr.indent))];
        let (head, mut why) = self.reason_of(i, &s.q);
        match s.marked().is_empty() {
            true => lead.push(Span::styled(head, grey)),
            false => lead.push(Span::styled(format!("{MARK} {head}"), mine())),
        }
        // A sentence follows it.
        let ends = why.is_empty() || why.ends_with(['.', '!', '?', '…']);
        let stop = if ends { "" } else { "." };
        if s.q.lasting && !s.marked().is_empty() {
            why.push_str(stop);
            why.push_str(" This one is yours to pick.");
        }
        if s.q.multi_select && !s.marked().is_empty() {
            let changes = box_changes(s);
            match fr.fit.why || changes.is_empty() {
                true if changes.is_empty() => {}
                true => {
                    why.push_str(if s.q.lasting { "" } else { stop });
                    why.push_str(&changes);
                }
                false => why = changes.trim_start().to_owned(),
            }
        }
        let used: usize = lead.iter().map(Span::width).sum();
        lead.push(Span::styled(" · ", grey));
        let next = vec![Span::raw(" ".repeat(fr.indent + 2))];
        let room = fr.edge.saturating_sub(used + 3).max(8);
        let most = match (fr.full, fr.fit.why) {
            (true, _) => None,
            (_, true) => Some(2),
            _ => Some(1),
        };
        out.wrapped(lead, next, &why, linker, room, most, Style::new());
    }

    /// What the assistant says of question `q` of `i`: in whose voice, and why.
    fn reason_of(&self, i: &AItem, q: &DialogQuestion) -> (&'static str, String) {
        let why = q.why.as_deref().map(one_line).unwrap_or_default();
        if !q.pick.is_empty() {
            let why = if why.is_empty() {
                "It fits best.".into()
            } else {
                why
            };
            return (rests_on(q), why);
        }
        if let Some(u) = &i.unread {
            return ("Not read", self.why_unread(i, u));
        }
        let first = i.brief.as_deref().and_then(|b| b.look_first.as_deref());
        // Once something was opened that reason is over.
        let looked = first.is_some() && self.has_looked(i);
        let s = Slot::of(q);
        let why = match why.is_empty() || looked {
            false => why,
            true if first.is_some() && !looked => "Not until you've seen it.".into(),
            true if looked => "It is yours to judge.".into(),
            true if self.ask_waits(i) => "Its session was asked for more first.".into(),
            true if !s.leans().is_empty() => {
                let which: Vec<String> = s.leans().iter().map(|n| (n + 1).to_string()).collect();
                let which = which.join(" and ");
                format!("It recommends {which}; I have nothing of yours on this.")
            }
            true if self.assistant_level_of(i) == Level::Watch => {
                let text = self.in_field() || self.assistant.writing();
                let key = if text { "esc, then l" } else { "l" };
                format!("I don't read questions at watch: {key} changes that.")
            }
            true => "I have nothing of yours on this.".into(),
        };
        ("No pick", why)
    }

    /// Why it was not read, and when it is.
    fn why_unread(&self, i: &AItem, u: &super::super::Unread) -> String {
        let on = match self.assistant_session_of(i) {
            Some(s) => s.machine.clone(),
            None => "its machine".to_owned(),
        };
        let at = u.next_at.map(clock);
        let again = |what: &str| match &at {
            Some(at) => format!("{what} at {at}."),
            None => String::new(),
        };
        let failed = |how: &str| match (u.last, u.failures) {
            (true, 2..) => {
                format!("The read failed twice{how}. This one is yours to pick.")
            }
            (true, _) => format!("The read failed{how}. This one is yours to pick."),
            _ => format!("The read failed{how}. {}", again("I try once more")),
        };
        let every = |why: &str| match &at {
            Some(at) => format!("{why} I try again at {at}."),
            None => format!("{why} I try again every 10 minutes."),
        };
        let text = match u.why.as_str() {
            "limit" => format!("Today's reads are used up. {}", again("I read it")),
            "allowance" => every("My share of the pool is used up."),
            "capacity" => every("The pool is nearly full."),
            "no_machine" => format!("{on} is offline. I read it when it is back."),
            "timed_out" => failed(" (timed out)"),
            "rules" => "My rules file can't be read.".to_owned(),
            "agent" => format!("{on}'s pooltime is too old to read it."),
            _ => failed(""),
        };
        text.trim().to_owned()
    }

    /// Every answer with its reason, and the row that sends them.
    fn dialog_submit(&self, out: &mut CardLines, i: &AItem, f: &Fill, linker: Linker, fr: &Frame) {
        let grey = Style::new().fg(GREY);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let head = f.of.iter().map(|s| s.header().width()).max().unwrap_or(0) + 1;
        let head = head.min(fr.edge.saturating_sub(fr.indent) / 3);
        let at = fr.indent + head + 2;
        let room = fr.edge.saturating_sub(at).max(8);
        let first = out.len();
        let beside = self.width as usize >= SIDE_FROM;
        let mut read = 0;
        for (n, s) in f.of.iter().enumerate() {
            let label = format!("{}:", cut_cols(&s.header(), head.saturating_sub(1)));
            let gap = " ".repeat((head + 2).saturating_sub(label.width()));
            let mut spans = vec![Span::raw(" ".repeat(fr.indent)), Span::raw(label + &gap)];
            if fr.full || fr.fit.asks > 0 {
                // What each is the answer to, in as many rows as there is room for.
                let one = Fill {
                    tab: Tab::Question(n),
                    ..f.clone()
                };
                let most = if fr.full { ASK_MOST } else { fr.fit.asks };
                let (rows, whole) = about(i, &one, beside).in_short(linker, room, most);
                let of = rows.len();
                let from = out.len();
                for (mark, words) in rows {
                    spans.push(Span::styled(mark, grey));
                    out.rich(spans, words, grey);
                    spans = vec![Span::raw(" ".repeat(at))];
                }
                out.plain_links(from);
                for (at, l) in out.lines[from..].iter_mut().enumerate() {
                    if whole {
                        note_row(l, Row::Asks { n, at, of });
                    }
                    // The page is no place to scroll to them.
                    if fr.full {
                        note_row(l, Row::Read(read));
                        read += 1;
                    }
                }
            }
            let from = out.len();
            let marked = s.marked();
            let picked = s.picked();
            if picked.iter().any(|n| marked.contains(n)) {
                spans.push(Span::styled(format!("{MARK} "), mine()));
            }
            let mut said: Vec<Span<'static>> = Vec::new();
            for n in &picked {
                if !said.is_empty() {
                    said.push(Span::raw(", "));
                }
                let style = if marked.contains(n) {
                    bold
                } else {
                    Style::new()
                };
                said.push(Span::styled(linker.shown(&s.q.options[*n].label), style));
            }
            if let Some(w) = s.own_words() {
                if !said.is_empty() {
                    said.push(Span::raw(", "));
                }
                said.push(Span::raw(one_line(w)));
            }
            if said.is_empty() {
                said.push(Span::styled("not answered yet", Style::new().fg(AMBER)));
            }
            for l in wrap_spans(said, room.saturating_sub(2).max(8)) {
                spans.extend(l);
                out.push(Line::from(spans));
                spans = vec![Span::raw(" ".repeat(at))];
            }
            if let Some(note) = s.note() {
                let note = cut_cols(&one_line(note), room.saturating_sub(6));
                out.push(Line::from(vec![
                    Span::raw(" ".repeat(at)),
                    Span::styled("Note: ", grey),
                    Span::raw(note),
                ]));
            }
            for l in &mut out.lines[from..] {
                note_row(l, Row::Read(read));
                read += 1;
            }
            if !fr.fit.why && s.as_marked() {
                continue;
            }
            if let Some(why) = self.submit_reason(i, s, linker) {
                let most = match (fr.full, fr.fit.told) {
                    (true, _) => usize::MAX,
                    (_, true) => 2,
                    _ => 1,
                };
                let mut lines = wrap(&why, room);
                if lines.len() > most {
                    let rest = lines.split_off(most - 1).join(" ");
                    lines.push(cut_cols(&rest, room));
                }
                for l in lines {
                    out.push(Line::from(vec![
                        Span::raw(" ".repeat(at)),
                        Span::styled(l, grey),
                    ]));
                }
            }
        }
        out.reads = read;
        if fr.fit.gap {
            out.push(Line::raw(""));
        }
        let from = out.len();
        let blue = Style::new().fg(LAVENDER);
        let text = match f.unanswered() {
            None => "Submit answers".to_owned(),
            Some(n) => format!("Answer {}", f.of[n].header()),
        };
        let blue = if f.asleep { grey } else { blue };
        out.push(Line::from(vec![
            Span::raw(" ".repeat(fr.indent)),
            Span::styled(format!("❯ {text}"), blue),
        ]));
        out.must.push((from, out.len()));
        out.keep = Some((first, out.len()));
    }

    /// Under an answer on `Submit`: why the assistant would give it, or what is the owner's in it.
    fn submit_reason(&self, i: &AItem, s: &Slot, linker: Linker) -> Option<String> {
        let (head, why) = self.reason_of(i, &s.q);
        let why = linker.shown(&why);
        let marked = s.marked();
        let label = |n: &usize| linker.shown(&s.q.options[*n].label);
        if marked.is_empty() {
            return (!s.answered()).then(|| format!("{head}: {why}"));
        }
        if s.as_marked() {
            return Some(format!("{head}: {}", lower_first(&why)));
        }
        if !s.answered() {
            return Some(format!("{MARK} {head} \"{}\".", label(&marked[0])));
        }
        if !s.q.multi_select {
            return Some(format!("Yours. {MARK} {head} \"{}\".", label(&marked[0])));
        }
        let picked = s.picked();
        let names = |of: Vec<&usize>| of.into_iter().map(label).collect::<Vec<_>>().join(", ");
        let added = names(picked.iter().filter(|n| !marked.contains(n)).collect());
        let left = names(marked.iter().filter(|n| !picked.contains(n)).collect());
        let mut said: Vec<String> = Vec::new();
        if !added.is_empty() {
            let is = if added.contains(", ") { "are" } else { "is" };
            said.push(format!("{added} {is} yours"));
        }
        if s.own_words().is_some() {
            said.push("your own words too".into());
        }
        if !left.is_empty() {
            said.push(format!("you left out {MARK} {left}"));
        }
        Some(format!("{}.", said.join("; ")))
    }

    /// The owner's words that go with nothing, and how to put them in.
    fn dialog_aside(&self, out: &mut CardLines, f: &Fill, fr: &Frame) {
        let Some(last) = f.aside.last() else {
            return;
        };
        let room = fr.edge.saturating_sub(fr.indent).max(8);
        let key = match f.slot() {
            // Its `y` is another.
            _ if self.assistant.confirming() => String::new(),
            Some(_) if self.assistant.writing() => " · ctrl+y puts it in".to_owned(),
            Some(s) if s.q.multi_select => format!(" · {} then ctrl+y puts it in", s.own() + 1),
            Some(_) => " · space then ctrl+y puts it in".to_owned(),
            None => String::new(),
        };
        let head = format!("{} kept, not sent: ", f.aside.len());
        let left = room.saturating_sub(head.width() + key.width() + 2).max(8);
        let words = cut_cols(&one_line(last), left);
        out.push(Line::from(vec![
            Span::raw(" ".repeat(fr.indent)),
            Span::styled(head, Style::new().fg(AMBER)),
            Span::raw(format!("\"{words}\"")),
            Span::styled(key, Style::new().fg(GREY)),
        ]));
    }

    /// The keys, in the tool's words; or what `enter` does where that is more than an answer.
    fn dialog_hint(&self, out: &mut CardLines, i: &AItem, f: &Fill, fr: &Frame, waits: bool) {
        let grey = Style::new().fg(GREY);
        let amber = Style::new().fg(AMBER);
        let st = &self.assistant;
        let room = fr.edge.saturating_sub(fr.indent).max(8);
        let lead = || Span::raw(" ".repeat(fr.indent));
        let asks = self.dialog_asks(i, f).filter(|_| !f.asks_first());
        if st.confirm.as_ref().is_some_and(|c| c.id == i.id) {
            let (pieces, own) = self.anyway(asks.as_ref());
            if !pieces.is_empty() {
                let mut does = vec![Span::styled("y ", Style::new().fg(LAVENDER))];
                does.extend(act_spans(pieces));
                for l in wrap_spans(does, room) {
                    out.push(Line::from([vec![lead()], l].concat()));
                }
            }
            for l in self.asked_lines(own).iter().flat_map(|l| wrap(l, room)) {
                out.push(Line::from(vec![lead(), Span::styled(l, amber)]));
            }
            return;
        }
        let writing = st.dialog_writes().is_some_and(|(id, _)| id == i.id);
        let full = f.unanswered().is_none();
        let several = f.several();
        let note = f.slot().is_some_and(Slot::is_note);
        // Several go from where they are together.
        let here = f.tab != Tab::Job && (!several || f.tab == Tab::Submit);
        let sends = full && here && !f.asleep && !waits && !f.changed;
        let ready = full && f.tab != Tab::Job && !f.asleep && !waits && !f.changed;
        if ready && st.reads_on.get() && !self.message_waits() {
            let own = f
                .slot()
                .map(|s| format!(" · {} to pick", span_of(s.own() + 1)));
            // It was tried.
            let all = match (self.is_too_small(), fr.full) {
                (true, _) => "the window is too small to answer here".to_owned(),
                (_, true) => "enter to read on".to_owned(),
                _ => "enter for all of its question".to_owned(),
            };
            let ways = [
                own.filter(|_| !writing && !f.in_field())
                    .map(|o| format!("{all}{o}")),
                Some(all),
            ];
            let text = ways.into_iter().flatten().find(|w| w.width() <= room);
            let text = text.unwrap_or_default();
            out.push(Line::from(vec![lead(), Span::styled(text, amber)]));
            return;
        }
        let asks = asks.filter(|_| sends);
        let pieces = asks.map_or(Vec::new(), |a| a.pieces(NAME_MOST, false));
        let one = sends && several && !i.hook && self.dialog_by_question();
        let one = one && f.of.iter().any(|s| s.q.whose == Whose::Its);
        let one_message = |out: &mut CardLines| {
            if one {
                let text = "goes as one message: its dialog takes one answer from here";
                let text = cut_cols(text, room);
                out.push(Line::from(vec![lead(), Span::styled(text, grey)]));
            }
        };
        if pieces.iter().any(|(_, sure)| *sure) {
            let mut does = vec![Span::styled("enter ", Style::new().fg(LAVENDER))];
            // What it is marked as is nothing that `enter` does.
            if pieces[0].0.starts_with("this decision ") {
                does.push(Span::styled("to submit · ", grey));
            }
            does.extend(act_spans(pieces));
            does.push(Span::styled(" · 5 seconds to take it back with u", grey));
            for l in wrap_spans(does, room) {
                out.push(Line::from([vec![lead()], l].concat()));
            }
            one_message(out);
            return;
        }
        let own = f.slot().map_or(0, Slot::own);
        let moved =
            f.of.iter()
                .any(|s| !s.marked().is_empty() && !s.as_marked());
        let enter = match (full, several) {
            (true, true) if f.tab != Tab::Submit => format!("enter for all {} answers", f.of.len()),
            (true, _) => "enter to submit".to_owned(),
            (false, _) => "enter for the next question".to_owned(),
        };
        // What only comes up in the answer is said beside the key; the first that fits.
        let unsure = (st.returned.get(&i.id)).is_some_and(|r| r.unconfirmed);
        let ways: Vec<String> = if f.changed && writing {
            vec!["it changed: look at it · enter sends nothing yet".into()]
        } else if writing && f.asleep {
            vec!["your answer came back: enter keeps your words, unsent".into()]
        } else if writing {
            let what = match (full, note) {
                (true, _) if several => "enter for all of your answers",
                (true, true) => "enter to submit with the note",
                (true, false) => "enter to submit",
                _ => "enter for the next question",
            };
            vec![
                format!("{what} · shift+enter new line · esc to stop"),
                format!("{what} · esc to stop"),
            ]
        } else if f.tab == Tab::Job {
            let opens = self.looks_here();
            vec![match opens {
                true => "→ or enter for the question · v to open it".into(),
                false => "→ or enter for the question".into(),
            }]
        } else if f.asleep && unsure {
            vec![
                "it may have arrived: o opens the session · tab to send it again".into(),
                "it may have arrived: o opens the session".into(),
            ]
        } else if f.changed && !f.asleep {
            vec!["it changed: look again, then enter".into()]
        } else if f.asleep {
            vec!["tab for what you gave here · it was not sent".into()]
        } else if self.message_waits() && full {
            vec!["enter once its message is here".into()]
        } else if waits && full {
            vec!["enter in a moment".into()]
        } else if f.tab == Tab::Submit {
            let n = span_of(f.of.len());
            let mine = if moved || f.given {
                " · tab for my picks again"
            } else {
                ""
            };
            vec![
                format!("{enter} · {n} or ←/→ to change one{mine}"),
                format!("{enter} · {n} or ←/→ to change one"),
                format!("{enter} · {n} to change one"),
            ]
        } else if let Some(s) = f.slot() {
            if s.q.multi_select && f.in_field() && s.typed().is_none() {
                let way = "type your answer · ↑ for the options";
                vec![format!("{way} · {enter}"), way.into()]
            } else if s.q.multi_select && f.on_own() {
                let way = "space to go on writing · ↑ for the options";
                vec![format!("{way} · {enter}"), way.into()]
            } else if s.q.multi_select {
                let n = span_of(own + 1);
                if !s.answered() && !s.leans().is_empty() {
                    let mine = match several {
                        true => "tab for all my picks",
                        false => "tab to tick mine",
                    };
                    let ways = [
                        format!("{mine} · space or {n} to toggle · then enter"),
                        format!("{mine} · {n} to toggle"),
                    ];
                    let way = ways.iter().find(|w| w.width() <= room).unwrap_or(&ways[1]);
                    out.push(Line::from(vec![lead(), Span::styled(way.clone(), grey)]));
                    return;
                }
                let enter = match (s.answered(), several) {
                    (true, _) => enter,
                    (false, false) => "then enter to submit".to_owned(),
                    // This one is the last without an answer, or there are more.
                    (false, true) => match f.of.iter().filter(|s| !s.answered()).count() {
                        1 => format!("then enter for all {} answers", f.of.len()),
                        _ => "then enter for the next question".to_owned(),
                    },
                };
                let turn = if several { " · ←/→ to switch" } else { "" };
                let short = if several { " · ←/→" } else { "" };
                vec![
                    format!("space or {n} to toggle{turn} · {enter}"),
                    format!("space or {n} to toggle{short} · {enter}"),
                    format!("{n} to toggle · {enter}"),
                ]
            } else if f.asks_first() {
                let ask = format!("enter to ask it · {} to pick", span_of(own + 1));
                match s.typed() {
                    Some(_) => vec![
                        format!("{ask} · your words are not sent"),
                        "enter to ask it · your words are not sent".into(),
                    ],
                    None => vec![ask],
                }
            } else if f.in_field() {
                let other = match own {
                    0 => "esc for other keys",
                    _ => "↑ for the options",
                };
                match s.typed() {
                    None => vec![format!("type your answer · {other}")],
                    Some(_) => vec![
                        format!("{enter} · type to go on · {other}"),
                        format!("{enter} · type to go on"),
                    ],
                }
            } else if !s.answered() {
                let marked = s.leans();
                match (s.at, marked.first()) {
                    _ if own == 0 => vec!["space to type your answer".into()],
                    _ if f.on_own() => {
                        vec!["space to type your answer · ↑ for the options".into()]
                    }
                    (Some(_), _) => vec![format!("space to type · {} to pick", span_of(own + 1))],
                    (None, Some(_)) if several => {
                        let n = span_of(own + 1);
                        vec![
                            format!("tab for all my picks · {n} to pick here · ←/→ to switch"),
                            format!("tab for all my picks · {n} to pick here"),
                        ]
                    }
                    (None, Some(n)) => vec![
                        format!("tab or {} to pick it · then enter to submit", n + 1),
                        format!("tab or {} to pick it · then enter", n + 1),
                    ],
                    (None, None) => vec![
                        format!(
                            "{} to pick · space to type your own · then enter to submit",
                            span_of(own + 1)
                        ),
                        format!("{} to pick · space to type · then enter", span_of(own + 1)),
                    ],
                }
            } else if s.at == Some(own) && own == 0 {
                vec![format!("{enter} · space to go on writing"), enter.clone()]
            } else if f.on_own() {
                vec![
                    format!("{enter} · space to go on writing · ↑ for the options"),
                    format!("{enter} · ↑ for the options"),
                ]
            } else if !s.marked().is_empty() && !s.as_marked() {
                vec![
                    format!("{enter} with your pick · tab for mine again"),
                    "enter to submit · tab for my pick again".into(),
                ]
            } else if s.note().is_some() {
                vec![
                    format!(
                        "{enter} with the note · {} to pick · space to change it",
                        span_of(own + 1)
                    ),
                    format!("{enter} with the note · {} to pick", span_of(own + 1)),
                    "enter to submit with the note".into(),
                ]
            } else {
                vec![
                    format!(
                        "{enter} · {} to pick · space to add a note",
                        span_of(own + 1)
                    ),
                    format!("{enter} · {} to pick · space for a note", span_of(own + 1)),
                    format!("{enter} · {} to pick", span_of(own + 1)),
                ]
            }
        } else {
            Vec::new()
        };
        let mentions: Vec<String> = pieces.into_iter().map(|(text, _)| text).collect();
        let ways: Vec<String> = match mentions.is_empty() {
            true => ways,
            false => {
                let said = mentions.join(" · ");
                let with = |w: &String| match w.split_once(" · ") {
                    _ if !w.starts_with("enter") => format!("{w} · {said}"),
                    Some((enter, rest)) => format!("{enter} · {said} · {rest}"),
                    None => format!("{w} · {said}"),
                };
                let short = format!("enter to submit · {said}");
                ways.iter().map(with).chain([short]).collect()
            }
        };
        let fits = |t: &&String| t.width() <= room;
        let text = ways.iter().find(fits).or(ways.last());
        let text = text.map(|t| cut_cols(t, room)).unwrap_or_default();
        out.push(Line::from(vec![lead(), Span::styled(text, grey)]));
        one_message(out);
    }
}

fn mine() -> Style {
    Style::new().fg(MINE).add_modifier(Modifier::BOLD)
}

/// The mark in its column: it stands out at a glance, and is a sign of its own without colour.
fn chip() -> Style {
    mine().add_modifier(Modifier::REVERSED)
}

/// `Your rule: …` after a colon, where only the first word starts it.
fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().unwrap_or_default();
    // "I", an acronym or a quote stays.
    let next = chars.clone().next();
    match next.is_some_and(char::is_lowercase) || (first == 'A' && next == Some(' ')) {
        true => first.to_lowercase().chain(chars).collect(),
        false => text.to_owned(),
    }
}

/// What the owner changed of the boxes the assistant would tick.
fn box_changes(s: &Slot) -> String {
    let (marked, picked) = (s.marked(), s.picked());
    if picked.is_empty() && !s.touched {
        // They were never ticked.
        return String::new();
    }
    let name = |of: Vec<&usize>| {
        let of: Vec<String> = of.into_iter().map(|n| (n + 1).to_string()).collect();
        of.join(", ")
    };
    let off = name(marked.iter().filter(|n| !picked.contains(n)).collect());
    let on = name(picked.iter().filter(|n| !marked.contains(n)).collect());
    match (off.is_empty(), on.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!(" You left out {off}."),
        (true, false) => format!(" You added {on}."),
        (false, false) => format!(" You left out {off} and added {on}."),
    }
}

/// The owner's words at `slot`, after `lead`, with the cursor where they are written.
fn typed(
    out: &mut CardLines,
    lead: Vec<Span<'static>>,
    col: usize,
    slot: &Slot,
    writing: bool,
    style: Style,
    edge: usize,
) {
    let chars: Vec<char> = slot.words.text.chars().collect();
    let rows = slot.words.rows(edge.saturating_sub(col + 1).max(8));
    let cursor = slot.words.cursor.min(chars.len());
    let on = (rows.iter()).rposition(|(a, _)| *a <= cursor).unwrap_or(0);
    let on = if writing { on } else { 0 };
    let from = (on + 1).saturating_sub(WORDS_MOST);
    let to = (from + WORDS_MOST).min(rows.len());
    let mut lead = Some(lead);
    for (k, (a, b)) in rows[from..to].iter().enumerate() {
        let mut spans = lead
            .take()
            .unwrap_or_else(|| vec![Span::raw(" ".repeat(col))]);
        if writing && from + k == on {
            let before: String = chars[*a..cursor.max(*a)].iter().collect();
            out.cursor = Some((out.len(), col + before.width()));
        }
        let text: String = chars[*a..*b].iter().collect();
        let more = (k + from + 1 == to && to < rows.len()).then_some(" …");
        spans.extend(super::super::tag_spans(&text, style));
        spans.extend(more.map(Span::raw));
        out.push(Line::from(spans));
    }
    if rows.is_empty() {
        out.push(Line::from(lead.unwrap_or_default()));
    }
}
