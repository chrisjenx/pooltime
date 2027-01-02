//! Which of all that a session said before it asked belongs to its question: at most one message, whole.
//! Most of what it said are notes on its work, which say nothing about the question. Long reports and
//! handovers are among them too, so length alone tells nothing: what belongs also speaks of the same
//! things as the question. The rules were found on 330 real questions (#434); every view goes by them.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::sync::LazyLock;

use pooltime_plugin::{Belongs, OpenQuestion, Question, Shown};
use regex::Regex;
use serde_json::Value;

use super::peek::{cut, first_text, redact, written_at, MAX_TEXT};
use super::shown::{links, owners, pictures, INSIDE, MAX_ROW};
use crate::fleet::ask::{is_ask, without_pooltimes};
use crate::fleet::dialog::TOOL;
use crate::fleet::looks::is_picture;
use crate::fleet::transcript::Block;

/// Characters: what is shorter, in one piece and without a list, a table or a file, is a note.
const NOTE: usize = 400;
/// The most pictures and files with a question.
const MAX_SHOWN: usize = 30;
/// Said above a summary: it may speak of pictures "linked here" that are not there. Plain, as no view
/// draws `*this*`.
const ONLY_A_SUMMARY: &str =
    "Only this summary of its message is left. The whole text and its links were not kept.";
/// The same, after a whole message that the question may not mean.
const ANOTHER: &str = "Right before it asked, it wrote another message.";
/// Said where no picture is linked and others stand in for it.
const NOT_LINKED: &str =
    "The pictures here are those it drew or looked at since your last word: it may \
    have meant others.";
/// Said where a picture is spoken of and there is none at all.
const NO_PICTURE: &str = "No picture was found that goes with it.";
/// The most of the pictures that no message links.
const MAX_DRAWN: usize = 12;
/// More than this made in one folder were cut or converted by a script, not drawn for somebody.
const HEAP: usize = 30;
/// How much of a transcript's end is read, until the owner's last word is in it.
const FAR: [u64; 3] = [2 << 20, 16 << 20, 48 << 20];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("it is tested")
}

/// A list, a heading, a table, code, a quote or a link to a file.
static LAID_OUT: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?im)^\s*(?:[-*•]|\d{1,2}[.)])\s+\S|^\s*#{1,6}\s|^\s*\|.*\||^\s*```|^\s*>|\]\([^)\n]{1,500}\.(?:png|jpe?g|gif|webp|svg|pdf|html|mp4|md|txt|csv|diff|patch)>?\)",
    )
});
/// Written by Claude Code itself after an interruption.
static NOTHING: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^no response requested\.?$"));
/// It sends its reader to something written before it.
static BACK: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\babove\b|\b(?:my|last|previous|the) message\b|\bmessage (?:just )?before\b")
});
/// It is about something to look at.
static LOOK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:pictures?|photos?|screens?|screenshots?|mock-?ups?|mocks?|draw(?:n|ing|ings)|images?|video|shown|looks?|designs?|layouts?|icons?|logos?|colou?rs?|themes?|versions?|before and after|\d{1,2}[a-h])\b",
    )
});
/// What names a place and says nothing: the address of a link, one written out, a path.
static ADDRESS: LazyLock<Regex> =
    LazyLock::new(|| re(r"\]\([^)\n]{0,500}\)|https?://\S+|(?:^|\s)[~/]\S*/\S+"));
/// The address of a link.
static MARKDOWN: LazyLock<Regex> = LazyLock::new(|| re(r"\]\(<?([^)\n>]{1,500})>?\)"));
static PICTURE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\.(?:png|jpe?g|gif|webp|svg)\b"));
static WORD: LazyLock<Regex> = LazyLock::new(|| re(r#"[^\W\d_][\w'-]{2,}|\d[\d',."-]*\d"#));
static PARAGRAPHS: LazyLock<Regex> = LazyLock::new(|| re(r"\n\s*\n"));
static ASKS: LazyLock<Regex> = LazyLock::new(|| re(r#"\?["')*\]]*(?:\s|$)"#));
const STOP: &str = "the a an and or of to in on for is it its this that with as at by be are was \
    you your my me we our they them from not no yes now so if may shall should can could do does did have \
    has will what which how when where one two only also than then there these those would like into out \
    up go keep make new still";

/// A message of a session, as it wrote it: what of it is shown has to be redacted.
#[derive(Clone, Debug, Default)]
pub(super) struct Message {
    text: String,
    at: Option<u64>,
    /// Its turn ended with it.
    ends: bool,
    /// Only a summary of what it wrote together with the dialog, see [`update`].
    summary: bool,
    /// The folder it was in.
    cwd: String,
}

fn words(text: &str) -> HashSet<String> {
    let text = ADDRESS.replace_all(text, " ").to_lowercase();
    let all = WORD.find_iter(&text).map(|w| w.as_str());
    let all = all.filter(|w| !STOP.split_whitespace().any(|s| s == *w));
    all.map(str::to_owned).collect()
}

fn for_the_owner(text: &str) -> bool {
    let long = text.chars().count();
    long >= NOTE || long >= 150 && LAID_OUT.is_match(text)
}

/// Whether it puts a question to its reader: in its first paragraph or its last two.
fn asks(text: &str) -> bool {
    let parts = PARAGRAPHS.split(text.trim());
    let parts: Vec<&str> = parts.filter(|p| !p.trim().is_empty()).collect();
    let last = parts.len().saturating_sub(2);
    let mut all = parts.iter().take(1).chain(&parts[last..]);
    all.any(|p| ASKS.is_match(p))
}

/// All that `q` says to its owner.
fn asked(q: &Question) -> String {
    let told = q.options.iter();
    let told = told.flat_map(|o| [Some(o.label.as_str()), o.description.as_deref()]);
    let all: Vec<&str> = [Some(q.question.as_str())]
        .into_iter()
        .chain(told)
        .flatten()
        .collect();
    all.join("\n")
}

/// What is left of a text that was written right before a tool or a dialog, and the id of its message.
/// Since Opus 5.5 the API mostly gives such a text back as a summary of a few sentences in a block of
/// thinking (Claude Code asks for it as `updates`): the text and its links are written nowhere. The
/// thinking itself is empty there, so what has words is never that.
fn update(row: &Value, block: &Value) -> Option<(String, String)> {
    let of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if of(block, "type")? != "thinking" || of(row, "thinkingDisplay")? != "updates" {
        return None;
    }
    let text = of(block, "thinking")?.trim().to_owned();
    (!text.is_empty()).then_some((of(row.get("message")?, "id")?, text))
}

/// A message that may belong to the question.
struct Near<'a> {
    /// How much it speaks of the same things.
    same: f64,
    /// The same, less for one that lies far back: that has to be the closer to it.
    score: f64,
    /// How many came after it.
    left: usize,
    message: &'a Message,
}

/// The message of `said` (the oldest first) that belongs to `q`: the one written for it, or none.
/// Only where no whole message does: the summary that is left of one written together with the dialog.
/// It is too short to be told by its looks.
fn chosen<'a>(said: &'a [Message], q: &Question) -> Option<&'a Message> {
    let fits = |m: &&Message| {
        let (about, its) = (words(&asked(q)), words(&m.text));
        // `q` points at it, or is too short to share words with it.
        about.len() < 8 || BACK.is_match(&q.question) || same(&about, &its) >= 0.25
    };
    let summary = said.last().filter(|m| m.summary);
    whole(said, q).or_else(|| summary.filter(fits))
}

/// How much two texts speak of the same things, by their words.
fn same(about: &HashSet<String>, its: &HashSet<String>) -> f64 {
    let most = about.len().min(its.len()).max(8);
    about.intersection(its).count() as f64 / most as f64
}

/// The whole message that belongs to `q`, or none.
fn whole<'a>(said: &'a [Message], q: &Question) -> Option<&'a Message> {
    let about = words(&asked(q));
    let said = said
        .iter()
        .filter(|m| !m.summary && !NOTHING.is_match(m.text.trim()));
    let said: Vec<&Message> = said.collect();
    let near = said.into_iter().rev().enumerate().filter(|(_, m)| {
        // It ended its turn there and asked nothing: a report.
        for_the_owner(&m.text) && !(m.ends && !asks(&m.text))
    });
    let near = near.map(|(left, message)| {
        let same = same(&about, &words(&message.text));
        let score = same - (0.005 * left as f64).min(0.15);
        Near {
            same,
            score,
            left,
            message,
        }
    });
    let near: Vec<Near> = near.collect();
    let last = match about.len() {
        // "Is the tone right?" shares no words with the ten texts before it.
        0..8 => near.first().filter(|n| n.left <= 2),
        _ => near.first().filter(|n| n.left == 0 && n.same >= 0.25),
    };
    if let Some(last) = last.filter(|_| BACK.is_match(&q.question)) {
        return Some(last.message);
    }
    // The last thing it said, or one that puts the same to the owner; else one that speaks of just
    // what the question does.
    let same = |n: &&Near| n.left > 0 && n.same >= 0.35 && n.score >= 0.3 && asks(&n.message.text);
    let mut best: Vec<&Near> = last.into_iter().chain(near.iter().filter(same)).collect();
    if best.is_empty() {
        best = near.iter().filter(|n| n.score >= 0.6).collect();
    }
    // The newest of those that are as close.
    let best = best.into_iter().reduce(|a, b| match b.score > a.score {
        true => b,
        false => a,
    });
    best.map(|n| n.message)
}

/// Whether `text` has the file name `name` as a word.
fn names(text: &str, name: &str) -> bool {
    let inside = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut all = text.match_indices(name);
    !name.is_empty() && all.any(|(i, _)| !text[..i].ends_with(inside))
}

/// The pictures and files that `q` or its `message` names. Where they name no picture and `q` is about
/// something to look at: all pictures the session showed. Showed it none, or is only a summary left of what
/// it wrote: also those it `drew`.
fn shown(said: &[Message], drew: &[Shown], q: &Question, message: Option<&Message>) -> Vec<Shown> {
    let asked = asked(q);
    let cwd = said.last().map_or("", |m| m.cwd.as_str());
    let its = message.map(|m| (m.text.as_str(), m.cwd.as_str(), m.at, "message"));
    let named = its
        .into_iter()
        .chain([(asked.as_str(), cwd, None, "dialog")]);
    let of = |(text, cwd, at, from): (&str, &str, Option<u64>, &str)| {
        let all = links(text, cwd).into_iter();
        let files = all.filter(|(l, _)| {
            // Of a folder only its name is said.
            !l.target.contains("://") && !l.target.ends_with(INSIDE)
        });
        let one = |(l, _): (crate::fleet::looks::Look, String)| Shown {
            label: l.label,
            target: l.target,
            at,
            from: from.to_owned(),
            ..Shown::default()
        };
        files.map(one).collect::<Vec<_>>()
    };
    let mut out: Vec<Shown> = named.flat_map(of).collect();
    // By its name alone, as it was shown earlier: the newest of that name.
    let theirs = said.iter();
    let theirs = theirs.flat_map(|m| of((&m.text, &m.cwd, m.at, "message")));
    let mut theirs: Vec<Shown> = theirs.collect();
    let text = [asked.as_str(), message.map_or("", |m| &m.text)].join("\n");
    let file = |s: &Shown| s.target.rsplit('/').next().unwrap_or_default().to_owned();
    let mut by_name: Vec<Shown> = Vec::new();
    for s in theirs.iter().rev() {
        let mut had = out.iter().chain(&by_name);
        if !had.any(|o| file(o) == file(s)) && names(&text, &file(s)) {
            by_name.push(s.clone());
        }
    }
    by_name.sort_by_key(|s| text.find(&file(s)));
    out.append(&mut by_name);
    let (look, lost) = (LOOK.is_match(&asked), message.is_some_and(|m| m.summary));
    let wanted = look || lost && BACK.is_match(&q.question);
    if wanted && !out.iter().any(|s| is_picture(&s.target)) {
        theirs.retain(|s| is_picture(&s.target));
        if lost || theirs.is_empty() {
            theirs.extend(drawn(drew));
        } else {
            let mut all = drawn(drew);
            all.append(&mut theirs);
            theirs = all;
        }
        out.extend(theirs.split_off(theirs.len().saturating_sub(MAX_SHOWN)));
    } else if wanted {
        out.extend(drawn(drew));
    }
    let mut seen = HashSet::new();
    out.retain(|s| seen.insert(s.target.clone()));
    out.truncate(MAX_SHOWN);
    let links = [text.as_str(), asked.as_str()].join("\n");
    for s in &mut out {
        let mut all = MARKDOWN.captures_iter(&links);
        let name = file(s);
        s.had = all.any(|c| c[1].rsplit('/').next() == Some(&name))
            || drew.iter().any(|d| file(d) == name);
    }
    out
}

/// The newest of the pictures that a session `drew` or looked at, each once, without the heaps it made.
fn drawn(drew: &[Shown]) -> Vec<Shown> {
    let folder = |s: &Shown| s.target.rsplit_once('/').map_or("", |(f, _)| f).to_owned();
    let mut made: HashMap<String, HashSet<&str>> = HashMap::new();
    for s in drew.iter().filter(|s| s.from == "made") {
        made.entry(folder(s)).or_default().insert(&s.target);
    }
    let heap = |s: &Shown| s.from == "made" && made[&folder(s)].len() > HEAP;
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    for s in drew.iter().rev().filter(|s| !heap(s)) {
        if out.len() < MAX_DRAWN && seen.insert(s.target.as_str()) {
            out.push(s.clone());
        }
    }
    out.reverse();
    out
}

/// Once it was looked which of its files open ([`Shown::wont`]): what doesn't is left out of `b`, but for a
/// picture that `q` or its message names and that there was ([`Shown::had`]), as its owner has to know that it
/// is missing. What it drew stands in only where none that is named opens. And where the pictures are not the
/// ones that were linked, or none is left, `b` says so; that none is, only where `looked`.
pub fn looked_at(b: &mut Belongs, q: &Question, looked: bool) {
    let asked = asked(q);
    let text = [asked.as_str(), &b.said].join("\n");
    let summary = b.said.contains(ONLY_A_SUMMARY);
    let names_it = |s: &Shown| {
        let file = s.target.rsplit('/').next().unwrap_or_default();
        is_picture(file) && matches!(s.from.as_str(), "message" | "dialog") && names(&text, file)
    };
    let stand_in = |s: &Shown| matches!(s.from.as_str(), "made" | "sent" | "seen");
    // Of a message that is whole, also one that only an earlier message links is what it meant.
    let linked = b.shown.iter().any(|s| {
        let its = names_it(s)
            || !summary && is_picture(&s.target) && matches!(s.from.as_str(), "message" | "dialog");
        its && s.wont.is_none()
    });
    b.shown.retain(|s| match s.wont {
        None => !(linked && stand_in(s)),
        Some(_) => names_it(s) && s.had,
    });
    let pictures = b.shown.iter().filter(|s| is_picture(&s.target));
    let none_looked_for =
        looked && b.shown.is_empty() && summary && LOOK.is_match(&text.replace(ONLY_A_SUMMARY, ""));
    let note = match pictures.map(|s| s.from.as_str()).collect::<Vec<_>>() {
        none if none.is_empty() && none_looked_for => NO_PICTURE,
        all if all.iter().any(|f| matches!(*f, "made" | "sent" | "seen")) => NOT_LINKED,
        _ => return,
    };
    b.said = match b.said.is_empty() {
        true => note.to_owned(),
        false => format!("{note}\n\n{}", b.said),
    };
}

/// `said` without the note that no picture was found, for a page that shows pictures beside it.
pub fn without_none_found(said: &str) -> &str {
    let found = said.strip_prefix(NO_PICTURE);
    found.map_or(said, str::trim_start)
}

/// `said` without the note on its pictures.
pub fn without_note(said: &str) -> &str {
    let mut all = [NOT_LINKED, NO_PICTURE].into_iter();
    let found = all.find_map(|n| said.strip_prefix(n));
    found.map_or(said, str::trim_start)
}

/// What belongs to each question of the `dialog`, of all in the transcript at `path` that the session
/// said between its owner's last word and that dialog; `keep` as for [`super::peek::parse_live`]. None at all where nothing does.
pub(super) fn read(
    path: &Path,
    dialog: &OpenQuestion,
    mut keep: impl FnMut(&str) -> bool,
) -> std::io::Result<Vec<Belongs>> {
    let (mut said, mut drew) = (Vec::new(), Vec::new());
    for far in FAR {
        let whole;
        (said, drew, whole) = since(path, far, &dialog.tool_use_id, &mut keep)?;
        if whole {
            break;
        }
    }
    let one = |q: &Question| {
        let message = chosen(&said, q);
        let text = |m: &Message| cut(&redact(&m.text), MAX_TEXT);
        // It points at what was written last, and that may be the one that is lost.
        let lost = said
            .last()
            .filter(|m| m.summary && BACK.is_match(&q.question));
        Belongs {
            said: match (message, lost) {
                (None, _) => String::new(),
                (Some(m), _) if m.summary => format!("{ONLY_A_SUMMARY}\n\n{}", text(m)),
                (Some(m), None) => text(m),
                (Some(m), Some(l)) => {
                    format!("{}\n\n{ANOTHER} {ONLY_A_SUMMARY}\n\n{}", text(m), text(l))
                }
            },
            at: message.and_then(|m| m.at),
            shown: shown(&said, &drew, q, message),
        }
    };
    let all: Vec<Belongs> = dialog.questions.iter().map(one).collect();
    match all.iter().all(|b| *b == Belongs::default()) {
        true => Ok(Vec::new()),
        false => Ok(all),
    }
}

/// The pictures and files that go with `text`, the last message of the session in the transcript at `path`;
/// `keep` as for [`super::peek::parse_live`].
pub(super) fn with_message(
    path: &Path,
    text: &str,
    mut keep: impl FnMut(&str) -> bool,
) -> std::io::Result<Vec<Shown>> {
    let mut said = Vec::new();
    for far in FAR {
        let whole;
        (said, _, whole) = since(path, far, "", &mut keep)?;
        if whole {
            break;
        }
    }
    let its = Question {
        question: text.to_owned(),
        ..Question::default()
    };
    let mut all = shown(&said, &[], &its, None);
    for s in &mut all {
        s.from = "message".into();
    }
    Ok(all)
}

/// What the session said since its owner's last word, typed or as the answer to a dialog, in the last
/// `far` bytes: up to the call `dialog`, or to the end where that is not written; the pictures it drew, gave or
/// looked at meanwhile; and whether that word is in them, or they are the whole file.
fn since(
    path: &Path,
    far: u64,
    dialog: &str,
    keep: &mut impl FnMut(&str) -> bool,
) -> std::io::Result<(Vec<Message>, Vec<Shown>, bool)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(len.saturating_sub(far)))?;
    let (mut said, mut drew, mut whole) = (Vec::new(), Vec::new(), len <= far);
    // The last it wrote before a tool, where only a summary of it is left.
    let mut left: Option<(String, Message)> = None;
    // A move can write a row twice.
    let mut had = HashSet::new();
    for line in BufReader::with_capacity(1 << 16, file).split(b'\n') {
        let line = line?;
        if line.len() > MAX_ROW {
            continue;
        }
        let line = String::from_utf8_lossy(&line);
        // Most rows are what tools were given and gave back.
        // After a summary each counts: it is for the tool that comes next.
        let speaks = line.contains("\"assistant\"")
            && (left.is_some()
                || ["\"text\"", "\"updates\"", TOOL]
                    .iter()
                    .any(|t| line.contains(t))
                || line.contains("\"tool_use\"") && PICTURE.is_match(&line));
        let owners_own = line.contains("\"human\"") || line.contains("\"answers\"");
        if !speaks && !owners_own {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let is = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
        let uuid = row.get("uuid").and_then(Value::as_str);
        if is("isSidechain") || is("isApiErrorMessage") || uuid.is_some_and(|u| !keep(u)) {
            continue;
        }
        if uuid.is_some_and(|u| !had.insert(u.to_owned())) {
            continue;
        }
        if owners_own && (typed(&line, &row) || answered(&row)) {
            said.clear();
            drew.clear();
            left = None;
            whole = true;
        }
        if row.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let content = row.pointer("/message/content").and_then(Value::as_array);
        let ends = row.pointer("/message/stop_reason").and_then(Value::as_str) == Some("end_turn");
        for c in content.into_iter().flatten() {
            if !dialog.is_empty() && c.get("id").and_then(Value::as_str) == Some(dialog) {
                let id = row.pointer("/message/id").and_then(Value::as_str);
                said.extend(left.filter(|(of, _)| id == Some(of)).map(|(_, m)| m));
                return Ok((said, drew, whole));
            }
            let message = |text: &str, summary: bool| Message {
                text: text.to_owned(),
                at: written_at(&row),
                ends,
                summary,
                cwd: (row.get("cwd").and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_owned(),
            };
            if c.get("type").and_then(Value::as_str) == Some("tool_use") {
                // It was a note on this tool, not on the dialog.
                left = None;
                let cwd = row.get("cwd").and_then(Value::as_str);
                let its = pictures(c, cwd.unwrap_or_default()).into_iter();
                drew.extend(its.map(|(l, from)| Shown {
                    label: l.label,
                    target: l.target,
                    at: written_at(&row),
                    from: from.to_owned(),
                    ..Shown::default()
                }));
            }
            if let Some((of, text)) = update(&row, c) {
                left = Some((of, message(&text, true)));
                continue;
            }
            let text = c.get("text").and_then(Value::as_str).unwrap_or_default();
            let text = text.trim();
            if c.get("type").and_then(Value::as_str) != Some("text") || text.is_empty() {
                continue;
            }
            left = None;
            said.push(message(text, false));
        }
    }
    // The dialog isn't written before it is answered, and nothing came after this.
    if !dialog.is_empty() {
        said.extend(left.map(|(_, m)| m));
    }
    Ok((said, drew, whole))
}

/// Whether the owner typed `row`, or sent pictures alone; not what pooltime wrote for them.
fn typed(line: &str, row: &Value) -> bool {
    let is = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    let human = row.pointer("/origin/kind").and_then(Value::as_str) == Some("human")
        && row.get("type").and_then(Value::as_str) == Some("user")
        && !is("isMeta")
        && !is("isCompactSummary");
    let text = match owners(line) {
        // Also one that waited for its turn, which is no message by itself.
        Some(e) => {
            let text = e.blocks.iter().filter_map(|b| match b {
                Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            });
            text.collect::<Vec<_>>().join("\n")
        }
        None if human => first_text(row).to_owned(),
        None => return false,
    };
    let text = text.trim();
    !text.starts_with("[Request interrupted")
        && (text.is_empty() || !without_pooltimes(text).is_empty())
}

/// Whether the owner answered a dialog in `row`.
fn answered(row: &Value) -> bool {
    let given = row.pointer("/toolUseResult/answers");
    let mut given = given.and_then(Value::as_object).into_iter().flatten();
    given.any(|(_, v)| match v {
        Value::String(s) => !s.trim().is_empty() && !is_ask(s),
        Value::Array(a) => !a.is_empty(),
        _ => false,
    })
}

#[cfg(test)]
mod tests;
