//! What the owner typed in a session, read from its transcript for an assistant's list
//! ([`crate::fleet::words`]): their messages, also short ones and those of a branch that was rewound,
//! the words they gave a slash command, and their answers in question dialogs. Not what Claude Code
//! marks as another's: a session's message, a task's notice, a script's prompt, a suggestion.

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;

use pooltime_plugin::Question;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::arrived::said;
use super::peek::{self, redact, DialogRows};
use super::shown::owners;
use super::state::parse_iso_ms;
use super::transcript::split_reply_images;
use super::unwritten;
use crate::fleet::ask::without_pooltimes;
use crate::fleet::dialog::{self, DialogAnswer};
use crate::fleet::list::MAX_TEXT;
use crate::fleet::transcript::Block;
use crate::fleet::words::{Start, Typed, MAX_BYTES, MAX_RAW, MAX_ROWS};

/// The most kept of what was asked (bytes).
const MAX_ASKED: usize = 4 * 1024;
/// What stands for a message that is only pictures.
const ONLY_PICTURES: &str = "(a picture)";
/// Before the end of what was read, so many bytes tell whether the file is still the same.
const MARK: u64 = 256;

/// What was read of a transcript.
#[derive(Debug, Default)]
pub struct Read {
    pub typed: Vec<Typed>,
    /// Up to where, and the [`MARK`] there: what the next read starts from.
    pub to: u64,
    pub mark: String,
    /// The dialogs that are open there.
    pub open: Open,
    /// There is more.
    pub more: bool,
}

/// The question dialogs with no answer yet, by the id of their call, each with the id that it went by
/// before that was written.
pub type Open = Vec<(String, String)>;
/// The most of them that are kept.
const MAX_OPEN: usize = 64;
/// How much older than what is asked for a row may be: the clocks of two machines differ, and the
/// server knows better.
const CLOCKS: u64 = 10 * 60 * 1000;

/// What was typed since `since` in the transcript at `path`, from byte `from` on: from its start where
/// it isn't the file any more that had `mark` before there. `open`: the dialogs that were open there.
pub fn read(
    path: &Path,
    (from, mark, open): (u64, &str, &Open),
    since: u64,
) -> std::io::Result<Read> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let same = from <= len && marked(&mut file, from)? == mark;
    let mut to = if same { from } else { 0 };
    file.seek(SeekFrom::Start(to))?;
    let mut lines = BufReader::with_capacity(1 << 16, file);
    let mut out = Read::default();
    let mut asks = Asks {
        path,
        open: if same { open.clone() } else { Open::new() },
        done: Vec::new(),
        rows: None,
    };
    let (mut line, mut bytes) = (Vec::new(), 0);
    let mut before = to > 0;
    loop {
        line.clear();
        let n = lines.read_until(b'\n', &mut line)?;
        // The end, or a row still being written.
        if n == 0 || line.last() != Some(&b'\n') {
            break;
        }
        if out.typed.len() >= MAX_ROWS || bytes >= MAX_BYTES {
            out.more = true;
            break;
        }
        to += n as u64;
        let has = |what: &str| memchr::memmem::find(&line, what.as_bytes()).is_some();
        let calls = has(dialog::TOOL) && has("\"assistant\"");
        if !(calls || has("\"human\"") || asks.open.iter().any(|(id, _)| has(id))) {
            continue;
        }
        let line = String::from_utf8_lossy(&line);
        let Ok(row) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if calls && asks.note(&row) {
            continue;
        }
        let typed = message(&line, &row, before).or_else(|| asks.answer(&row));
        before |= row.pointer("/origin/kind").and_then(Value::as_str) == Some("human");
        if let Some(t) = typed.filter(|t| t.at.saturating_add(CLOCKS) >= since && !t.id.is_empty())
        {
            bytes += t.text.len() + t.asked.as_deref().map_or(0, str::len);
            out.typed.push(t);
        }
    }
    out.to = to;
    out.open = asks.open;
    out.mark = marked(lines.get_mut(), to)?;
    Ok(out)
}

/// A fingerprint of what stands right before byte `at`.
fn marked(file: &mut std::fs::File, at: u64) -> std::io::Result<String> {
    use std::io::Read as _;
    if at == 0 {
        return Ok(String::new());
    }
    let from = at.saturating_sub(MARK);
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = vec![0; (at - from) as usize];
    file.read_exact(&mut bytes)?;
    Ok(hex::encode(&Sha256::digest(&bytes)[..12]))
}

pub(crate) fn cut(text: &str, max: usize) -> String {
    match text.len() > max {
        true => format!("{}…", &text[..text.floor_char_boundary(max)]),
        false => text.to_owned(),
    }
}

/// The message that `row` is, written `line`, where the owner typed it, as the row has it: what of
/// it is theirs is told by [`shape`], once what was passed on is known. `before`: there was one before it
/// in this conversation.
fn message(line: &str, row: &Value, before: bool) -> Option<Typed> {
    let of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let e = owners(line)?;
    let queued = row.get("attachment");
    let content = match queued {
        Some(a) => a.get("prompt")?,
        None => row.pointer("/message/content")?,
    };
    let mut pictures = 0;
    let mut texts = Vec::new();
    let mut whole = true;
    for b in &e.blocks {
        match b {
            Block::Text { text, truncated } => {
                whole &= !truncated;
                texts.push(text.as_str());
            }
            Block::Image { .. } => pictures += 1,
            _ => {}
        }
    }
    let text = match whole {
        true => texts.join("\n"),
        // The transcript's own cut is shorter than a list's.
        false => {
            let all = said(content);
            redact(&split_reply_images(&all).map_or(all, |(text, _)| text))
        }
    };
    // A bare slash command says nothing, but may be what was passed on.
    if !matches!(command(&text), Command::Bare(Some(_))) {
        shape(&text, pictures)?;
    }
    // A message waits in the queue under an id of its own, and has the time it was typed.
    let id = queued.and_then(|a| of(a, "source_uuid"));
    let at = queued.and_then(|a| of(a, "timestamp")).or(e.at);
    let first = row.pointer("/turnPosition/promptIndex");
    let first = first.map_or(!before, |n| n.as_u64() == Some(1));
    let background = of(row, "sessionKind").as_deref() == Some("bg");
    Some(Typed {
        id: id.unwrap_or(e.uuid),
        at: parse_iso_ms(&at?)?,
        text: cut(&text, MAX_RAW),
        pictures,
        start: (queued.is_none() && background && first).then_some(Start::Unknown),
        ..Typed::default()
    })
}

/// When the owner wrote the row `line` in the session itself (Unix milliseconds), if they did: a message with
/// words of theirs or a picture, or an answer in a question dialog. Not a slash command: most are for Claude
/// Code (`/model`, `/compact`), not for the session.
pub(super) fn wrote_at(line: &[u8]) -> Option<u64> {
    let has = |what: &str| memchr::memmem::find(line, what.as_bytes()).is_some();
    let answers = has("\"toolUseResult\"") && has("\"answers\"");
    if !answers && !has("\"human\"") {
        return None;
    }
    let line = String::from_utf8_lossy(line);
    let row: Value = serde_json::from_str(&line).ok()?;
    if let Some(m) = message(&line, &row, true) {
        if as_command(&m.text).is_some() {
            return None;
        }
        return shape(&m.text, m.pictures).map(|_| m.at);
    }
    let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    if row.get("type").and_then(Value::as_str) != Some("user") || flag("isSidechain") {
        return None;
    }
    let result = row.get("toolUseResult")?;
    let given = result.get("answers")?.as_object()?;
    let asked = result.get("questions")?.as_array()?;
    let at = parse_iso_ms(row.get("timestamp")?.as_str()?)?;
    (!given.is_empty() && !asked.is_empty()).then_some(at)
}

/// What the owner said with a message.
#[derive(Debug, PartialEq, Eq)]
pub struct Said {
    pub text: String,
    /// What they quoted before it.
    pub asked: Option<String>,
}

/// What of a message, the text of its row, is the owner's word: not what pooltime wrote, nor what they
/// quote before it. `None`: nothing.
pub fn shape(row: &str, pictures: u32) -> Option<Said> {
    let text = match command(row) {
        Command::None => without_pooltimes(row),
        Command::Of(words) => words,
        Command::Bare(_) => return None,
    };
    let (asked, text) = quoted(&text);
    let text = match text.trim() {
        "" if pictures > 0 => ONLY_PICTURES,
        "" => return None,
        t => t,
    };
    Some(Said {
        text: cut(text, MAX_TEXT - 4),
        asked: asked.map(|a| cut(&a, MAX_ASKED)),
    })
}

/// The slash command that was typed where `row` is the text of one's row.
pub fn as_command(row: &str) -> Option<String> {
    match command(row) {
        Command::Of(all) | Command::Bare(Some(all)) => Some(all),
        _ => None,
    }
}

enum Command {
    None,
    /// The slash command and what was typed after it.
    Of(String),
    /// One with nothing after it, or a shell command and what one said: no words.
    Bare(Option<String>),
}

/// The slash command whose row says `text`.
fn command(text: &str) -> Command {
    let start = text.trim_start();
    let tag = |name: &str| {
        let (_, rest) = start.split_once(&format!("<{name}>"))?;
        // To the last end: the words may have the tag in them.
        Some(rest.rsplit_once(&format!("</{name}>"))?.0.trim())
    };
    if start.starts_with("<command-name>") || start.starts_with("<command-message>") {
        let name = tag("command-name").unwrap_or_default();
        return match tag("command-args").filter(|a| !a.is_empty()) {
            Some(args) => Command::Of(format!("{name} {args}")),
            None => Command::Bare(Some(name.to_owned())),
        };
    }
    let own = ["<bash-", "<local-command-"];
    match own.iter().any(|t| start.starts_with(t)) {
        true => Command::Bare(None),
        false => Command::None,
    }
}

/// What `text` quotes before anything else, which is somebody else's words, and the rest; all of it
/// where there is nothing else.
fn quoted(text: &str) -> (Option<String>, String) {
    const ASKED: &str = "You asked: \"";
    let is = |l: &&str| l.trim_start().starts_with('>') || l.starts_with(ASKED);
    let lines: Vec<&str> = text.trim().lines().collect();
    let quote = lines.iter().take_while(|l| is(l)).count();
    let rest = lines[quote..].join("\n");
    if quote == 0 || rest.trim().is_empty() {
        return (None, text.to_owned());
    }
    let bare = |l: &&str| {
        let l = l.trim_start().trim_start_matches('>').trim();
        let own = l.strip_prefix(ASKED).map(|l| l.trim_end_matches('"'));
        own.unwrap_or(l).to_owned()
    };
    let asked: Vec<_> = lines[..quote].iter().map(bare).collect();
    (Some(asked.join("\n")), rest)
}

/// The question dialogs of a transcript.
struct Asks<'a> {
    path: &'a Path,
    open: Open,
    /// Those that are over, with their questions: the same may be asked again.
    done: Vec<(String, Value)>,
    /// Those at the transcript's end, looked up once: one can be over since before this read began.
    rows: Option<DialogRows>,
}

impl Asks<'_> {
    /// Whether `row` is the session's; the dialogs that it opens.
    fn note(&mut self, row: &Value) -> bool {
        if row.get("type").and_then(Value::as_str) != Some("assistant") {
            return false;
        }
        let content = row.pointer("/message/content").and_then(Value::as_array);
        let calls = content.into_iter().flatten();
        for c in calls.filter(|c| c["type"] == "tool_use" && c["name"] == dialog::TOOL) {
            let Some(id) = c.get("id").and_then(Value::as_str) else {
                continue;
            };
            let path = self.path;
            let rows = (self.rows).get_or_insert_with(|| peek::dialogs(path).unwrap_or_default());
            let stood_in = match rows.stood_in_for(id) {
                Some(s) => s.to_owned(),
                None => {
                    let of = path.file_stem().unwrap_or_default().to_string_lossy();
                    let questions = c.pointer("/input/questions").cloned().unwrap_or_default();
                    let same = |(_, q): &&(String, Value)| *q == questions;
                    let before = self.done.iter().rfind(same).map(|(id, _)| id.as_str());
                    unwritten::stand_in(&of, &questions, before)
                }
            };
            self.open.push((id.to_owned(), stood_in));
            if self.open.len() > MAX_OPEN {
                self.open.remove(0);
            }
        }
        true
    }

    /// The owner's answers, where `row` is the result of a question dialog.
    fn answer(&mut self, row: &Value) -> Option<Typed> {
        let flag = |v: &Value, k: &str| v.get(k).and_then(Value::as_bool) == Some(true);
        if row.get("type").and_then(Value::as_str) != Some("user") || flag(row, "isSidechain") {
            return None;
        }
        let content = row.pointer("/message/content")?.as_array()?;
        let done = content.iter().find(|c| c["type"] == "tool_result")?;
        let id = done.get("tool_use_id")?.as_str()?;
        // Its call is before it, seen now or on an earlier read. Also one that was refused is over.
        let at = self.open.iter().position(|(open, _)| open == id)?;
        let (_, stood_in) = self.open.remove(at);
        let result = row.get("toolUseResult")?;
        if let Some(q) = result.get("questions") {
            self.done.push((id.to_owned(), q.clone()));
        }
        let given = result.get("answers")?.as_object()?;
        if flag(done, "is_error") {
            return None;
        }
        let raw = result.get("questions")?.as_array()?;
        let questions = peek::questions(result);
        let note = |q: &str| {
            let note = result.get("annotations")?.get(q)?.get("notes")?.as_str()?;
            Some(redact(note))
        };
        let answers = raw.iter().zip(&questions).filter_map(|(raw, q)| {
            let name = raw.get("question")?.as_str()?;
            let text = given.get(name)?.as_str()?;
            let answer = DialogAnswer {
                note: note(name),
                ..dialog::from_text(q, &redact(text))
            };
            Some((q, answer))
        });
        let answers: Vec<_> = answers.collect();
        let (text, asked, picked) = answered(&answers)?;
        Some(Typed {
            id: id.to_owned(),
            at: parse_iso_ms(row.get("timestamp")?.as_str()?)?,
            text,
            asked: Some(asked),
            picked,
            dialog: true,
            stood_in: Some(stood_in),
            ..Typed::default()
        })
    }
}

/// The answers of a dialog as a list keeps them: what they say, a line each, what was asked, and
/// whether a choice the session wrote is among them. `None` when they say nothing.
pub fn answered(answers: &[(&Question, DialogAnswer)]) -> Option<(String, String, bool)> {
    let says = |a: &DialogAnswer| !a.picked.is_empty() || a.words().is_some() || a.note().is_some();
    let all: Vec<_> = answers.iter().filter(|(_, a)| says(a)).collect();
    if all.is_empty() {
        return None;
    }
    // What is all in one's own words, or read back from a conversation, needs no more quotes.
    let line = |(q, a): &&(&Question, DialogAnswer)| {
        let q = Question {
            multi_select: q.multi_select && !a.picked.is_empty(),
            ..(*q).clone()
        };
        dialog::as_text(&[q], std::slice::from_ref(a))
    };
    // Several picks are written in quotes where a label has a comma.
    let has = |(q, a): &&(&Question, DialogAnswer)| {
        let words = a.words().map(|w| w.replace("\\\"", "\""));
        let within = |label: &str| {
            let words = words.as_deref().unwrap_or_default();
            !label.is_empty() && words.contains(label)
        };
        !a.picked.is_empty() || q.options.iter().any(|o| within(&o.label))
    };
    let text: Vec<_> = all.iter().map(line).collect();
    let asked: Vec<_> = all.iter().map(|(q, _)| q.question.as_str()).collect();
    Some((
        cut(&text.join("\n"), MAX_TEXT - 4),
        cut(&asked.join("\n"), MAX_ASKED),
        all.iter().any(has),
    ))
}

/// How far apart the start of a session and its first row may be.
const STARTED: u64 = 60 * 1000;

/// Who started the background job `job`, whose first message is from `at`, by what Claude Code's
/// background service has of it while it runs (2.1.358). [`Start::Unknown`] once it was started again.
pub fn started_by(config_dir: &Path, job: &str, at: u64) -> Start {
    let roster = std::fs::read(config_dir.join("daemon").join("roster.json")).ok();
    let roster = roster.and_then(|r| serde_json::from_slice::<Value>(&r).ok());
    let how = || -> Option<Start> {
        let start = roster.as_ref()?.get("workers")?.get(job)?.get("dispatch")?;
        let then = start.get("createdAt")?.as_u64()?;
        let anew = start.pointer("/launch/mode")?.as_str()? == "prompt";
        if !anew || then.abs_diff(at) > STARTED {
            return None;
        }
        // The sessions that it was started in, one inside the other; a comma alone for none.
        let by = start.pointer("/env/CLAUDE_CODE_LAUNCHED_BY_SESSION_IDS")?;
        let by = by.as_str()?.split(',').any(|id| !id.trim().is_empty());
        Some(if by { Start::Session } else { Start::Nobody })
    };
    how().unwrap_or_default()
}

#[cfg(test)]
mod tests;
