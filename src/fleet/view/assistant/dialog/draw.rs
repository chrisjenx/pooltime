//! How a decision's dialog is drawn: what the session said above it, then the tool's own shape,
//! with a column for the assistant's choice, a row with its reason and one with the keys.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::asks::{cut_cols, NAME_MOST};
use super::super::block::{act_spans, wrap_spans, Frame};
use super::super::brief::{told, Brief};
use super::super::home::{clip, ends};
use super::super::reply::CHANGED;
use super::super::rich::{CardLines, Linker};
use super::super::{clock, message_lines, one_line, wrap, AItem, App, Open};
use super::{rests_on, Fill, Slot, Tab, MARK, OWN};
use crate::fleet::guess;
use crate::fleet::proto::{DialogQuestion, OptionMeans, Whose};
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
    let at = indent + label_at(&slot.q) + if slot.note { "Note: ".len() } else { 0 };
    edge.saturating_sub(at + 1).max(8)
}

fn label_at(q: &DialogQuestion) -> usize {
    LABEL + if q.multi_select { BOX } else { 0 }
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
        None | Some(Whose::Its) => "",
        Some(Whose::ItsList) => "its question and its list",
        Some(Whose::MyOptions) => "its question, my options",
        Some(Whose::MyWording) => "my wording of its question, my options",
        Some(Whose::NothingAsked) => "it asked nothing; my question and options",
    }
}

/// What the session wrote before its question, a paragraph or list item each, without what the
/// dialog under it says again; and how many lines it wrote in all.
fn context(i: &AItem, f: &Fill) -> (Vec<String>, usize) {
    let Some(asked) = i.asked.as_deref() else {
        return (Vec::new(), 0);
    };
    let all: Vec<&str> = asked.text.lines().map(str::trim).collect();
    let count = all.iter().filter(|l| !l.is_empty()).count();
    let its = |s: &Slot| matches!(s.q.whose, Whose::Its | Whose::ItsList | Whose::MyOptions);
    let said: Vec<String> = (f.of.iter().filter(|s| its(s)))
        .map(|s| guess::plain(&one_line(&s.q.question)))
        .collect();
    let lists: Vec<String> = (f.of.iter())
        .filter(|s| s.q.whose == Whose::ItsList)
        .flat_map(|s| {
            s.q.options
                .iter()
                .map(|o| guess::plain(&one_line(&o.label)))
        })
        .collect();
    let linked = |l: &str| {
        // Only links, which have a row of their own.
        let l = l.trim_start_matches(['-', '*', ' ']);
        l.starts_with('[') && l.ends_with(')') && i.looks.iter().any(|k| l.contains(&k.target))
    };
    let mut out: Vec<String> = Vec::new();
    for l in all.into_iter().filter(|l| !l.is_empty() && !linked(l)) {
        let l = l.replace(['`', '*'], "");
        let mut text = guess::plain(&one_line(l.trim_start_matches(['#', '-', '*', '>', ' '])));
        if lists.iter().any(|o| text.starts_with(o.as_str())) {
            continue;
        }
        for q in &said {
            text = text.replace(q.as_str(), "").trim().to_owned();
        }
        if !text.is_empty() {
            out.push(text);
        }
    }
    (out, count)
}

/// The last `rows` rows of `said`, as one text, cut at its start.
fn last_rows(said: &[String], width: usize, rows: usize) -> Vec<String> {
    let lines = wrap(&said.join(" "), width);
    if lines.len() <= rows {
        return lines;
    }
    // Its first row starts with the mark of the cut; a row more is there to fill it from.
    let text = lines[lines.len() - rows - 1..].join(" ");
    let mut words: Vec<&str> = text.split(' ').collect();
    loop {
        let out = wrap(&format!("…{}", words.join(" ")), width);
        if out.len() <= rows || words.len() < 2 {
            return out;
        }
        words.remove(0);
    }
}

impl App {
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
        let target = self
            .assistant_session_of(i)
            .and_then(|s| self.link_target(s));
        let linker = Linker {
            target: target.as_ref(),
            prs: open.as_ref().map_or(&[], Open::prs),
            repo: crate::fleet::looks::repo_of(&i.project),
            looks: &i.looks,
        };
        self.dialog_context(&mut out, i, b, f, linker, fr);
        let gap = |out: &mut CardLines| {
            if fr.fit.gap {
                out.push(Line::raw(""));
            }
        };
        gap(&mut out);
        self.dialog_title(&mut out, f, fr);
        gap(&mut out);
        let from = out.len();
        match f.slot() {
            Some(s) => {
                let writing = self
                    .assistant
                    .dialog_writes()
                    .is_some_and(|(id, _)| id == i.id);
                self.dialog_question(&mut out, s, (writing, f.asleep), linker, fr);
                self.dialog_advice(&mut out, i, s, linker, fr);
            }
            None => self.dialog_submit(&mut out, i, f, fr),
        }
        let first = out.keep.map_or(from, |(at, _)| at);
        if fr.fit.gap {
            out.push(Line::raw(""));
        }
        let hint = out.len();
        self.dialog_hint(&mut out, i, f, fr, waits);
        out.pinned.push((hint, out.len()));
        out.keep = Some((first, out.len()));
        out
    }

    /// What the session said before it asked, what there is to look at, and what happened since.
    fn dialog_context(
        &self,
        out: &mut CardLines,
        i: &AItem,
        b: &Brief,
        f: &Fill,
        linker: Linker,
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
            (_, true) => "It asked",
            _ => "It asks",
        };
        let (said, lines) = context(i, f);
        let asked = i.asked.as_deref();
        let times = asked.filter(|a| a.times > 1).and_then(|a| {
            let first = clock(a.first_at?);
            Some(match a.times {
                2 => format!("twice, first at {first}"),
                n => format!("{n} times, first at {first}"),
            })
        });
        if fr.full {
            self.dialog_said(out, i, head, times.clone(), linker, fr);
        }
        let rows = fr.fit.said;
        if rows > 0 && !said.is_empty() && !fr.full {
            let all = match lines {
                0..=3 => "→ all of it".to_owned(),
                n => format!("→ all {n} lines"),
            };
            let whole = wrap(&said.join(" "), text_w);
            // With all of it here nothing says that there is more.
            let short = whole.len() > rows || lines > said.len() + 1;
            let more: Vec<String> = times.into_iter().chain(short.then_some(all)).collect();
            let more = more.join(" · ");
            let room = match more.is_empty() {
                false => text_w.saturating_sub(more.width() + 2).max(8),
                true => text_w,
            };
            let from = out.len();
            for (n, l) in last_rows(&said, room, rows).into_iter().enumerate() {
                out.push(Line::from(vec![
                    label(if n == 0 { head } else { "" }),
                    Span::styled(l, grey),
                ]));
                if n == 0 && !more.is_empty() {
                    out.right_align(vec![Span::styled(more.clone(), grey)], fr.edge);
                }
            }
            out.plain_links(from);
        }
        self.look_row(out, i, b, fr);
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
            out.wrapped(
                vec![label("Since")],
                next,
                &text,
                linker,
                text_w,
                most,
                grey,
            );
        }
        for (l, text) in told(b)
            .into_iter()
            .filter(|(l, _)| *l == "Blocked" && fr.fit.facts > 0)
        {
            let next = vec![Span::raw(" ".repeat(fr.text))];
            let most = (!fr.full).then_some(1);
            let white = Style::new();
            out.wrapped(vec![label(l)], next, &text, linker, text_w, most, white);
        }
    }

    /// All of what it said, on the card, with its question amber in it.
    fn dialog_said(
        &self,
        out: &mut CardLines,
        i: &AItem,
        head: &str,
        times: Option<String>,
        linker: Linker,
        fr: &Frame,
    ) {
        let grey = Style::new().fg(GREY);
        let asked = i.asked.as_deref();
        let Some(asked) = asked.filter(|a| !a.text.trim().is_empty()) else {
            return;
        };
        let lead = " ".repeat(fr.indent);
        out.push(Line::styled(format!("{lead}{head}"), grey));
        let at = asked.at.map(clock);
        let right: Vec<String> = at.into_iter().chain(times).collect();
        out.right_align(vec![Span::styled(right.join(" · "), grey)], fr.edge);
        let from = out.len();
        message_lines(out, &asked.text, fr.edge.saturating_sub(1), linker);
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

    /// `Ask · Guests`, or a tab for each question.
    fn dialog_title(&self, out: &mut CardLines, f: &Fill, fr: &Frame) {
        let grey = Style::new().fg(GREY);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let whose = whose_words(f);
        let mut spans = vec![Span::raw(" ".repeat(fr.indent)), Span::styled("Ask", bold)];
        if !f.several() {
            let h = f.of.first().map(Slot::header).unwrap_or_default();
            spans.push(Span::styled(" · ", grey));
            spans.push(Span::styled(h, bold));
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
                spans.push(tab("Submit".into(), f.tab == Tab::Submit));
            }
        }
        if !whose.is_empty() {
            let used: usize = spans.iter().map(Span::width).sum();
            let room = fr.edge.saturating_sub(used + 3);
            if room > 12 {
                let whose = cut_cols(whose, room);
                spans.push(Span::styled(format!(" · {whose}"), grey));
            }
        }
        out.push(Line::from(spans));
    }

    /// A question with its options, as the tool draws them.
    fn dialog_question(
        &self,
        out: &mut CardLines,
        s: &Slot,
        (writing, asleep): (bool, bool),
        linker: Linker,
        fr: &Frame,
    ) {
        let grey = Style::new().fg(GREY);
        let blue = Style::new().fg(LAVENDER);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let lead = || vec![Span::raw(" ".repeat(fr.indent))];
        let room = fr.edge.saturating_sub(fr.indent).max(8);
        out.wrapped(
            lead(),
            lead(),
            &s.q.question,
            linker,
            room,
            None,
            Style::new(),
        );
        let marked = s.marked();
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
            let on = s.at == Some(n);
            if let Some(d) = o.description.as_deref().filter(|d| !d.trim().is_empty()) {
                let most = (!on && !fr.fit.told && !fr.full).then_some(1);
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
        if words && s.note {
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
        if s.q.lasting && !s.marked().is_empty() {
            why.push_str(" This one is yours to pick.");
        }
        if s.q.multi_select && !s.marked().is_empty() {
            why.push_str(&box_changes(s));
        }
        let used: usize = lead.iter().map(Span::width).sum();
        lead.push(Span::styled(" · ", grey));
        let next = vec![Span::raw(" ".repeat(fr.indent + 2))];
        let room = fr.edge.saturating_sub(used + 3).max(8);
        let most = (!fr.full).then_some(2);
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
        let why = match why.is_empty() || looked {
            false => why,
            true if first.is_some() && !looked => "Not until you've seen it.".into(),
            true if looked => "It is yours to judge.".into(),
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
    fn dialog_submit(&self, out: &mut CardLines, i: &AItem, f: &Fill, fr: &Frame) {
        let grey = Style::new().fg(GREY);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let head = f.of.iter().map(|s| s.header().width()).max().unwrap_or(0) + 1;
        let head = head.min(fr.edge.saturating_sub(fr.indent) / 3);
        let at = fr.indent + head + 2;
        let room = fr.edge.saturating_sub(at).max(8);
        for s in &f.of {
            let label = format!("{}:", cut_cols(&s.header(), head.saturating_sub(1)));
            let gap = " ".repeat((head + 2).saturating_sub(label.width()));
            let mut spans = vec![Span::raw(" ".repeat(fr.indent)), Span::raw(label + &gap)];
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
                said.push(Span::styled(one_line(&s.q.options[*n].label), style));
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
            if !fr.fit.why && s.as_marked() {
                continue;
            }
            if let Some(why) = self.submit_reason(i, s) {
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
        out.keep = Some((from, out.len()));
    }

    /// Under an answer on `Submit`: why the assistant would give it, or what is the owner's in it.
    fn submit_reason(&self, i: &AItem, s: &Slot) -> Option<String> {
        let (head, why) = self.reason_of(i, &s.q);
        let marked = s.marked();
        let label = |n: &usize| one_line(&s.q.options[*n].label);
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
        let note = f.slot().is_some_and(|s| s.note);
        let sends = full && !f.asleep && !waits;
        let asks = asks.filter(|_| sends);
        let mut pieces = asks.map_or(Vec::new(), |a| a.pieces(NAME_MOST, false));
        let lasts = |s: &Slot| s.q.lasting && s.picked().iter().any(|n| s.marked().contains(n));
        let sure = pieces.iter().any(|(_, sure)| *sure);
        if sends && !sure && f.of.iter().any(lasts) {
            pieces.push(("does something that lasts".into(), true));
        }
        if pieces.iter().any(|(_, sure)| *sure) {
            let mut does = vec![Span::styled("enter ", Style::new().fg(LAVENDER))];
            does.extend(act_spans(pieces));
            does.push(Span::styled(" · 5 seconds to take it back with u", grey));
            for l in wrap_spans(does, room) {
                out.push(Line::from([vec![lead()], l].concat()));
            }
            return;
        }
        let own = f.slot().map_or(0, Slot::own);
        let several = f.several();
        let moved =
            f.of.iter()
                .any(|s| !s.marked().is_empty() && !s.as_marked());
        let enter = match (full, several) {
            (true, true) if f.tab != Tab::Submit => format!("enter to submit all {}", f.of.len()),
            (true, _) => "enter to submit".to_owned(),
            (false, _) => "enter for the next question".to_owned(),
        };
        // What only comes up in the answer is said beside the key; the first that fits.
        let ways: Vec<String> = if writing {
            let what = match (full, note) {
                (true, true) => "enter to submit with the note",
                (true, false) => "enter to submit",
                _ => "enter for the next question",
            };
            vec![
                format!("{what} · shift+enter new line · esc to stop"),
                format!("{what} · esc to stop"),
            ]
        } else if f.asleep {
            vec!["tab for what you gave here · it was not sent".into()]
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
            if s.q.multi_select {
                let n = span_of(own + 1);
                if !s.answered() && !s.marked().is_empty() {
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
                let turn = if several { " · ←/→ to switch" } else { "" };
                let short = if several { " · ←/→" } else { "" };
                vec![
                    format!("space or {n} to toggle{turn} · {enter}"),
                    format!("space or {n} to toggle{short} · enter to submit"),
                    format!("{n} to toggle · {enter}"),
                ]
            } else if f.asks_first() {
                vec![format!("enter to ask it · {} to pick", span_of(own + 1))]
            } else if !s.answered() {
                let marked = s.marked();
                match (s.at, marked.first()) {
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
                    (None, None) if own == 0 => vec!["space to type your answer".into()],
                    (None, None) => vec![
                        format!(
                            "{} to pick · space to type your own · then enter to submit",
                            span_of(own + 1)
                        ),
                        format!("{} to pick · space to type · then enter", span_of(own + 1)),
                    ],
                }
            } else if !s.marked().is_empty() && !s.as_marked() {
                vec![
                    format!("{enter} with your pick · tab for mine again"),
                    "enter to submit · tab for my pick again".into(),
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
        let one = several && full && !i.hook && self.dialog_by_question();
        let its = f.of.iter().any(|s| s.q.whose == Whose::Its);
        if one && its && f.tab == Tab::Submit {
            let text = "goes as one message: its dialog takes one answer from here";
            let text = cut_cols(text, room);
            out.push(Line::from(vec![lead(), Span::styled(text, grey)]));
        }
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
        (false, true) => format!(" You unticked {off}."),
        (true, false) => format!(" You added {on}."),
        (false, false) => format!(" You unticked {off} and added {on}."),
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
        spans.push(Span::styled(text, style));
        spans.extend(more.map(Span::raw));
        out.push(Line::from(spans));
    }
    if rows.is_empty() {
        out.push(Line::from(lead.unwrap_or_default()));
    }
}
