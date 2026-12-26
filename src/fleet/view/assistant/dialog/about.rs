//! What a question is about, in the order it was written: what the session said before the sentence that
//! asks, that sentence, and what follows it. Where there is no room some of it gives way, and how much
//! stands where it was.

use std::ops::Range;

use super::super::once::once;
use super::super::rich::{wrap, Linker, Piece};
use super::super::todo::{command, commands, plain};
use super::super::{code_rows, message_len, one_line, table, AItem};
use super::{Fill, Slot};
use crate::fleet::asking::{asking, list_mark, sentences, Asking};
use crate::fleet::guess;
use crate::fleet::proto::{DialogQuestion, Whose};

/// A question of more rows than this, with what follows it, is not whole beside the answers together: it is
/// read on its own tab.
pub(in crate::fleet::view::assistant) const ASK_MOST: usize = 3;

/// A line that the session wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Said {
    deep: usize,
    /// Of a list.
    mark: String,
    text: String,
    code: bool,
}

/// What stands around a question, and the question.
#[derive(Debug, Default)]
pub(super) struct About {
    lines: Vec<Said>,
    ask: Vec<Said>,
    after: Vec<Said>,
    /// What follows the question, as it was written.
    pub follows: String,
    /// Where in the session's message that begins: the card has it under the question.
    pub upto: Option<usize>,
    /// How many lines the message has, with the question.
    pub of: usize,
    /// There is more than these lines, whatever the room.
    pub more: bool,
}

/// One row: what stands before it, and its words.
pub(super) type Row = (String, Vec<Piece>);

/// A question in rows.
#[derive(Debug, Default)]
pub(super) struct Asks {
    /// How many rows there are before those of `ask`.
    pub above: usize,
    pub ask: Vec<Row>,
    pub after: Vec<Row>,
    /// How many there are under those of `after`.
    pub under: usize,
}

impl Asks {
    /// Not all of it is here.
    pub fn cut(&self) -> bool {
        self.above + self.under > 0
    }
}

/// How many of `rows` give way where there is room for `most`, and a row that says so.
fn left_out(rows: &[Row], most: usize) -> usize {
    match rows.len() <= most.saturating_add(1) {
        true => 0,
        false => rows.len() - most,
    }
}

/// `n` lines, for people.
pub(super) fn lines(n: usize) -> String {
    format!("{n} line{}", if n == 1 { "" } else { "s" })
}

impl Said {
    fn rows(&self, linker: Linker, width: usize) -> Vec<Row> {
        let lead = format!("{}{}", " ".repeat(self.deep), self.mark);
        let hang = " ".repeat(lead.chars().count());
        let room = width.saturating_sub(hang.len()).max(8);
        let rows = match self.code {
            true => (code_rows(&self.text, room).into_iter())
                .map(|l| vec![Piece::plain(l)])
                .collect(),
            false => wrap(&linker.fitted(&self.text, room), room, None),
        };
        let lead = |n| if n == 0 { lead.clone() } else { hang.clone() };
        let rows = rows.into_iter().enumerate();
        rows.map(|(n, r)| (lead(n), r)).collect()
    }
}

fn rows_of(lines: &[Said], linker: Linker, width: usize) -> Vec<Row> {
    lines.iter().flat_map(|l| l.rows(linker, width)).collect()
}

/// The lines of `question` with its marks.
fn asked_lines(question: &str) -> Vec<Said> {
    lines_of(question, |_| false)
}

/// The lines of `text` that say something, without those that `skip`, as they are read.
fn lines_of(text: &str, skip: impl Fn(&str) -> bool) -> Vec<Said> {
    lines_in(text, skip, |l| plain(&commands(l)))
}

/// The lines of `text` that say something, without those that `skip`, each as `read`.
fn lines_in(text: &str, skip: impl Fn(&str) -> bool, read: impl Fn(&str) -> String) -> Vec<Said> {
    let mut out = Vec::new();
    let mut code = false;
    for l in text.lines().map(str::trim_end) {
        let body = l.trim_start();
        if body.starts_with("```") {
            code = !code;
            continue;
        }
        let deep = l.chars().take_while(|c| *c == ' ').count();
        if code {
            if !body.is_empty() {
                out.push(Said {
                    deep: deep.min(16),
                    mark: String::new(),
                    text: command(body),
                    code: true,
                });
            }
            continue;
        }
        let deep = deep.min(4);
        let body = body.trim_start_matches(['>', ' ']);
        let (mark, rest) = body.split_at(list_mark(body));
        // A table is read cell by cell, without the line under its head.
        let cells = table::cells(rest);
        let text = match &cells {
            Some(_) if table::is_rule(rest) => continue,
            Some(r) => r.iter().map(|c| plain(c)).collect::<Vec<_>>().join(" · "),
            None => read(rest),
        };
        let text = one_line(&text);
        if text.is_empty() || skip(body) {
            continue;
        }
        out.push(Said {
            deep: if mark.is_empty() { 0 } else { deep },
            mark: mark.to_owned(),
            text,
            code: false,
        });
    }
    out
}

/// `text` before and after the words that ask, where they stand in it.
fn around<'a>(text: &'a str, asks: &[&str]) -> Option<(&'a str, &'a str)> {
    for ask in asks.iter().map(|a| a.trim()).filter(|a| !a.is_empty()) {
        if let Some(at) = text.rfind(ask) {
            let marks = ['*', '_', '#', '>', ' '];
            let before = text[..at].trim_end_matches(marks);
            // Of a list's item nothing is left but its mark.
            let line = before.rfind('\n').map_or(0, |n| n + 1);
            let last = before[line..].trim_start();
            let bare = !last.is_empty() && list_mark(&format!("{last} ")) > last.len();
            let after = text[at + ask.len()..].trim_start_matches(marks);
            return Some((if bare { &before[..line] } else { before }, after));
        }
        // The same words, without the marks in them.
        let read = |t: &str| guess::plain(&one_line(&plain(t)));
        let ask = read(ask);
        let mut end = text.len();
        for l in text.split_inclusive('\n').rev() {
            let from = end - l.len();
            let begins = |r: &Range<usize>| read(&l[r.start..]).starts_with(&ask);
            if let Some(r) = sentences(l)
                .into_iter()
                .rfind(|r| !ask.is_empty() && begins(r))
            {
                return Some((&text[..from + r.start], &text[from + r.end..]));
            }
            end = from;
        }
    }
    None
}

/// The question that `f` shows, where it shows one.
fn shown(f: &Fill) -> Option<&Slot> {
    match (&f.of[..], f.past) {
        ([one], true) => Some(one),
        (_, true) => None,
        _ => f.slot(),
    }
}

/// `q` as it is asked: one of a job that was put off is only asked for once more.
pub(super) fn asked_as(i: &AItem, q: &DialogQuestion) -> Asking {
    let read = |t: &str| once("asking", &[t], || asking(t));
    match i.later.is_some() {
        true => read("Is it done now?"),
        false => read(&q.question),
    }
}

/// The words of `text`, without its list mark and what ends it.
fn words_of(text: &str) -> String {
    let words = guess::plain(&one_line(&plain(text)));
    let words = words[list_mark(&words)..].trim();
    words.trim_end_matches(['.', ':', ';', ',']).to_owned()
}

/// Whether the line `words` is the option `label`, with nothing that its description `more` hasn't.
fn says_no_more(words: &str, label: &str, more: &str) -> bool {
    let Some(rest) = words.strip_prefix(label).filter(|_| !label.is_empty()) else {
        return false;
    };
    let said = rest.trim_start_matches([' ', ':', '-', '–', '—', '.']);
    rest.is_empty() || (said.len() < rest.len() && more.contains(said))
}

/// What the page has above the question of `f`. `beside`: the message stands beside it.
pub(super) fn about(i: &AItem, f: &Fill, beside: bool) -> About {
    let asked = i.asked.as_deref();
    let text = asked.map_or("", |a| a.text.as_str());
    let its = |s: &&Slot| matches!(s.q.whose, Whose::Its | Whose::ItsList | Whose::MyOptions);
    let options: Vec<(String, String)> = (f.of.iter())
        .filter(|s| s.q.whose == Whose::ItsList)
        .flat_map(|s| s.q.options.iter())
        .map(|o| {
            (
                words_of(&o.label),
                words_of(o.description.as_deref().unwrap_or("")),
            )
        })
        .collect();
    let questions: Vec<String> = (f.of.iter().filter(its))
        .map(|s| guess::plain(&one_line(&s.q.question)))
        .collect();
    let skip = &|l: &str| {
        let words = guess::plain(&one_line(&plain(l)));
        let words = words[list_mark(&words)..].trim();
        let bare = words_of(l);
        // Only links, which have a row of their own.
        let l = l.trim_start_matches(['-', '*', ' ']);
        let link = l.starts_with('[') && l.ends_with(')');
        (link && i.looks.iter().any(|k| l.contains(&k.target)))
            || options
                .iter()
                .any(|(label, more)| says_no_more(&bare, label, more))
            || questions.iter().any(|q| words == *q)
    };
    let slot = shown(f);
    let mut follows = String::new();
    let ask = slot.map(|s| asked_as(i, &s.q)).unwrap_or_default();
    let mut out = About {
        of: message_len(text),
        ..About::default()
    };
    if let Some(b) = super::job::job_of(i) {
        // Its steps have what is around them.
        if super::job::in_message(b, text).is_none() {
            out.lines = lines_of(text, skip);
            // What is asked is left out of a line that says more.
            for l in &mut out.lines {
                for q in &questions {
                    l.text = l.text.replace(q.as_str(), "").trim().to_owned();
                }
            }
            out.lines.retain(|l| !l.text.is_empty());
        }
    } else if asked.is_some_and(|a| !a.dialog.is_empty()) {
        // What was written before a dialog mostly is where the session is, not what it asks about.
        out.of += slot.map_or(0, |s| message_len(&s.q.question));
        out.more = slot.is_some() && !text.trim().is_empty() && !beside;
    } else {
        let quote = asked.and_then(|a| a.quote.as_deref());
        let first = f.of.iter().find(|s| its(s));
        let of = slot.filter(|s| its(s)).or(first).map(|s| &s.q.question);
        let asks: Vec<&str> = match f.several() {
            true => of.map(String::as_str).into_iter().chain(quote).collect(),
            false => quote.into_iter().chain(of.map(String::as_str)).collect(),
        };
        let found = around(text, &asks);
        let (before, mut after) = found.unwrap_or((text, ""));
        if !beside {
            out.lines = lines_of(before, skip);
        }
        if slot.is_none() {
            after = "";
        } else if f.several() {
            // It ends where the next one begins.
            let others = f.of.iter().filter(its).map(|s| s.q.question.trim());
            let next = others.filter_map(|q| after.find(q)).min();
            after = &after[..next.unwrap_or(after.len())];
        } else if found.is_some() {
            // What the assistant worded has the session's own sentence above it.
            let own = slot.is_some_and(|s| its(&s));
            let end = text.len() - after.len();
            out.upto = Some(if own { before.len() } else { end });
        }
        if !lines_of(after, skip).is_empty() {
            follows = after.trim_end().to_owned();
        }
    }
    // The words of the question that lead up to what it asks.
    let own = lines_of(&ask.before, |_| false);
    if !own.iter().all(|l| out.lines.contains(l)) {
        out.lines.extend(own);
    }
    if !follows.contains(ask.after.trim()) {
        let both = [ask.after.trim_end(), &follows].map(str::to_owned);
        follows = both.join("\n").trim_end().to_owned();
    }
    out.after = lines_of(&follows, skip);
    out.follows = follows;
    out.ask = match ask.before.is_empty() && ask.after.is_empty() {
        true => asked_lines(&ask.ask),
        // It is one sentence.
        false => asked_lines(&one_line(&ask.ask)),
    };
    out
}

impl About {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// What the owner reads before an answer goes.
    pub fn asked(&self) -> String {
        let ask = self.ask.iter().map(|l| l.text.as_str());
        ask.chain([self.follows.as_str()])
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The question and what follows it, where that is no more than `most` rows, else its first one. Whether
    /// that is all.
    pub fn in_short(&self, linker: Linker, width: usize, most: usize) -> (Vec<Row>, bool) {
        let all = |width| {
            let mut rows = rows_of(&self.ask, linker, width);
            rows.extend(rows_of(&self.after, linker, width));
            rows
        };
        let rows = all(width);
        if rows.len() <= most {
            return (rows, true);
        }
        let mut rows = all(width.saturating_sub(2));
        rows.truncate(1);
        if let Some((_, words)) = rows.last_mut() {
            words.push(Piece::plain(" …"));
        }
        (rows, false)
    }

    /// The question in at most `ask` rows, of which its end stays, and what follows it in `after`.
    pub fn asks(&self, linker: Linker, width: usize, (ask, after): (usize, usize)) -> Asks {
        let mut out = Asks {
            ask: rows_of(&self.ask, linker, width),
            after: rows_of(&self.after, linker, width),
            ..Asks::default()
        };
        out.above = left_out(&out.ask, ask);
        out.ask.drain(..out.above);
        out.under = left_out(&out.after, after);
        out.after.truncate(out.after.len() - out.under);
        out
    }

    /// All of it, where that is no more than `most` rows.
    pub fn all(&self, linker: Linker, width: usize, most: usize) -> Option<Vec<Row>> {
        let mut out = Vec::new();
        for l in &self.lines {
            out.extend(l.rows(linker, width));
            if out.len() > most {
                return None;
            }
        }
        Some(out)
    }

    /// Its first `most` rows.
    pub fn first(&self, linker: Linker, width: usize, most: usize) -> Vec<Row> {
        let mut out: Vec<Row> = Vec::new();
        for l in &self.lines {
            if out.len() > most {
                break;
            }
            out.extend(l.rows(linker, width.saturating_sub(2)));
        }
        if out.len() > most {
            out.truncate(most);
            if let Some((_, words)) = out.last_mut() {
                words.push(Piece::plain(" …"));
            }
        }
        out
    }

    /// The last `most` rows, and how many stand before them: that has a row of its own.
    pub fn last(&self, linker: Linker, width: usize, most: usize) -> (usize, Vec<Row>) {
        let mut rows = rows_of(&self.lines, linker, width);
        let cut = rows.len().saturating_sub(most);
        rows.drain(..cut);
        (cut, rows)
    }
}
