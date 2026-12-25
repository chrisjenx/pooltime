//! What a question is about: what the session said before the sentence that asks, in its own lines, and
//! as much of it as there is room for.

use std::ops::Range;

use super::super::asking::{asking, sentences, Asking};
use super::super::rich::{wrap, Linker, Piece};
use super::super::todo::{command, commands, plain};
use super::super::{list_mark, message_len, one_line, table, AItem};
use super::{Fill, Slot};
use crate::fleet::guess;
use crate::fleet::proto::{DialogQuestion, Whose};

/// The most rows of the sentence that asks, on the page.
pub(super) const ASK_MOST: usize = 3;

/// A line that the session wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Said {
    deep: usize,
    /// Of a list.
    mark: String,
    text: String,
    /// It has no sentences to cut it at.
    whole: bool,
}

/// What stands above a question.
#[derive(Debug, Default)]
pub(super) struct About {
    lines: Vec<Said>,
    /// How many lines the message has, with the question.
    pub of: usize,
    /// There is more than these lines, whatever the room.
    pub more: bool,
}

/// One row: what stands before it, and its words.
pub(super) type Row = (String, Vec<Piece>);

impl Said {
    /// Where it can begin.
    fn starts(&self) -> Vec<Range<usize>> {
        match self.whole {
            true => std::iter::once(0..self.text.len()).collect(),
            false => sentences(&self.text),
        }
    }

    /// It from the byte `from` on, in rows of `width`. `cut`: there is more before it.
    fn rows(&self, from: usize, cut: bool, linker: Linker, width: usize) -> Vec<Row> {
        let mark = if from == 0 { self.mark.as_str() } else { "" };
        let cut = match (cut, mark) {
            (false, _) => "",
            (true, "") => "…",
            (true, _) => "… ",
        };
        let lead = format!("{}{cut}{mark}", " ".repeat(self.deep));
        let hang = " ".repeat(lead.chars().count());
        let room = width.saturating_sub(hang.len()).max(8);
        let rows = wrap(&linker.words(&self.text[from..]), room, None);
        let lead = |n| if n == 0 { lead.clone() } else { hang.clone() };
        let rows = rows.into_iter().enumerate();
        rows.map(|(n, r)| (lead(n), r)).collect()
    }
}

/// The lines of `text` that say something, without those that `skip`.
fn lines_of(text: &str, skip: impl Fn(&str) -> bool) -> Vec<Said> {
    let mut out = Vec::new();
    let mut code = false;
    for l in text.lines().map(str::trim_end) {
        let body = l.trim_start();
        if body.starts_with("```") {
            code = !code;
            continue;
        }
        let deep = l.chars().take_while(|c| *c == ' ').count().min(4);
        if code {
            if !body.is_empty() {
                out.push(Said {
                    deep,
                    mark: String::new(),
                    text: command(body),
                    whole: true,
                });
            }
            continue;
        }
        let body = body.trim_start_matches(['>', ' ']);
        let (mark, rest) = body.split_at(list_mark(body));
        // A table is read cell by cell, without the line under its head.
        let cells = table::cells(rest);
        let text = match &cells {
            Some(_) if table::is_rule(rest) => continue,
            Some(r) => r.iter().map(|c| plain(c)).collect::<Vec<_>>().join(" · "),
            None => plain(&commands(rest)),
        };
        let text = one_line(&text);
        if text.is_empty() || skip(body) {
            continue;
        }
        out.push(Said {
            deep: if mark.is_empty() { 0 } else { deep },
            mark: mark.to_owned(),
            text,
            whole: cells.is_some(),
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
    match i.later.is_some() {
        true => asking("Is it done now?"),
        false => asking(&q.question),
    }
}

/// What the page has above the question of `f`. `beside`: the message stands beside it.
pub(super) fn about(i: &AItem, f: &Fill, beside: bool) -> About {
    let asked = i.asked.as_deref();
    let text = asked.map_or("", |a| a.text.as_str());
    let its = |s: &&Slot| matches!(s.q.whose, Whose::Its | Whose::ItsList | Whose::MyOptions);
    let options: Vec<String> = (f.of.iter())
        .filter(|s| s.q.whose == Whose::ItsList)
        .flat_map(|s| s.q.options.iter())
        .map(|o| guess::plain(&one_line(&o.label)))
        .collect();
    let questions: Vec<String> = (f.of.iter().filter(its))
        .map(|s| guess::plain(&one_line(&s.q.question)))
        .collect();
    let skip = |l: &str| {
        let words = guess::plain(&one_line(&plain(l)));
        let words = words[list_mark(&words)..].trim();
        // Only links, which have a row of their own.
        let l = l.trim_start_matches(['-', '*', ' ']);
        let link = l.starts_with('[') && l.ends_with(')');
        (link && i.looks.iter().any(|k| l.contains(&k.target)))
            || options.iter().any(|o| words.starts_with(o.as_str()))
            || questions.iter().any(|q| words == *q)
    };
    let slot = shown(f);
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
    } else if !beside {
        let quote = asked.and_then(|a| a.quote.as_deref());
        let first = f.of.iter().find(|s| its(s));
        let of = slot.filter(|s| its(s)).or(first).map(|s| &s.q.question);
        let asks: Vec<&str> = match f.several() {
            true => of.map(String::as_str).into_iter().chain(quote).collect(),
            false => quote.into_iter().chain(of.map(String::as_str)).collect(),
        };
        let (before, after) = around(text, &asks).unwrap_or((text, ""));
        out.lines = lines_of(before, skip);
        out.more = !lines_of(after, skip).is_empty();
    }
    // The words of the question that lead up to what it asks.
    let own = lines_of(&ask.before, |_| false);
    if !own.iter().all(|l| out.lines.contains(l)) {
        out.lines.extend(own);
    }
    out.more |= !ask.after.is_empty();
    out
}

impl About {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// All of it, where that is no more than `most` rows.
    pub fn all(&self, linker: Linker, width: usize, most: usize) -> Option<Vec<Row>> {
        let mut out = Vec::new();
        for l in &self.lines {
            out.extend(l.rows(0, false, linker, width));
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
            out.extend(l.rows(0, false, linker, width.saturating_sub(2)));
        }
        if out.len() > most {
            out.truncate(most);
            if let Some((_, words)) = out.last_mut() {
                words.push(Piece::plain(" …"));
            }
        }
        out
    }

    /// The last `most` rows, from the start of a sentence. The first line has only `first` columns.
    pub fn last(&self, linker: Linker, (width, first): (usize, usize), most: usize) -> Vec<Row> {
        let mut best: Option<Vec<Row>> = None;
        let mut under: Vec<Row> = Vec::new();
        'lines: for (n, l) in self.lines.iter().enumerate().rev() {
            for r in l.starts().iter().rev() {
                let cut = n > 0 || r.start > 0;
                let mut rows = l.rows(r.start, cut, linker, first);
                rows.extend(under.iter().cloned());
                if rows.len() > most {
                    break 'lines;
                }
                best = Some(rows);
            }
            let mut rows = l.rows(0, false, linker, width);
            rows.append(&mut under);
            under = rows;
        }
        best.unwrap_or_else(|| self.end(linker, first, most))
    }

    /// The end of a last sentence that is longer than `most` rows.
    fn end(&self, linker: Linker, width: usize, most: usize) -> Vec<Row> {
        let Some(l) = self.lines.last() else {
            return Vec::new();
        };
        let from = l.starts().last().map_or(0, |r| r.start);
        let words = linker.words(&l.text[from..]);
        let room = width.saturating_sub(1).max(8);
        // No row has more words than columns.
        let first = words.len().saturating_sub(most * room);
        for n in first..words.len() {
            let rows = wrap(&words[n..], room, None);
            if rows.len() <= most || n + 1 == words.len() {
                let lead = |n| if n == 0 { "…" } else { " " }.to_owned();
                let rows = rows.into_iter().take(most).enumerate();
                return rows.map(|(n, r)| (lead(n), r)).collect();
            }
        }
        Vec::new()
    }
}
