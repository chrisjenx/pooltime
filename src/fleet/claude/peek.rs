//! A session's peek: the question it has open, what it said since the owner's last message, its
//! recent tool calls (summarised and redacted, never their output), local images it mentioned,
//! and whether a terminal has it open. Read from the tail of the transcript on this machine.
//!
//! The transcript is Claude Code's internal JSONL; like `state.json` it is read defensively and
//! a shape this code doesn't know yields an empty peek, not an error.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Result;
use pooltime_plugin::{
    AskingMessage, LastMessage, OpenQuestion, OwnerWords, Peek, PeekWrote, Question,
    QuestionOption, ToolCall, ToolStatus,
};
use serde_json::Value;

use super::unwritten::is_stand_in;
use super::ClaudeCli;
use crate::fleet::agent::dialogs::same;
use crate::fleet::ask::{is_ask, is_pooltimes};
use crate::fleet::looks::from_home;
use crate::fleet::stall::{asked_by, asked_of_dialog, owner_questions, prompts, reads_as};

/// How much of the transcript's end is read.
pub(super) const TAIL_BYTES: u64 = 2_000_000;
pub const DEFAULT_TOOLS: usize = 12;
pub const MAX_TOOLS: usize = 50;
/// Messages kept in `said` (the newest).
pub(crate) const MAX_SAID: usize = 20;
pub(crate) const MAX_TEXT: usize = 20_000;
/// The most kept of what the owner said, in bytes.
const MAX_OWNER: usize = 400;
/// The most of an option's preview that is kept.
const MAX_PREVIEW: usize = 2_000;
const MAX_IMAGES: usize = 8;

impl ClaudeCli {
    /// Peek at the session `session_id` on this machine, with up to `tools` recent tool calls.
    pub async fn peek(&self, session_id: &str, tools: usize) -> Result<Peek> {
        self.peek_with(session_id, tools, false).await
    }

    /// [`Self::peek`], with what the session showed lately ([`super::shown`]; nobody looked yet
    /// whether it opens) when `shown`.
    pub async fn peek_with(&self, session_id: &str, tools: usize, shown: bool) -> Result<Peek> {
        let dir = self.resolved_config_dir();
        let sid = session_id.to_owned();
        let found = tokio::task::spawn_blocking(move || job_for_session(&dir, &sid)).await?;
        let job_id = match found {
            Some(j) => j,
            None => self.job_id_for_session(session_id).await?,
        };
        let (dir, sid, job) = (
            self.resolved_config_dir(),
            session_id.to_owned(),
            job_id.clone(),
        );
        let tools = tools.clamp(1, MAX_TOOLS);
        let dialogs_seen = self.dialogs.clone();
        let mut peek = tokio::task::spawn_blocking(move || {
            let state = read_state(&dir, &job);
            let path = transcript_path(&dir, &sid, state.as_ref());
            let mut peek = match path.as_deref().and_then(|p| Some((p, read_tail(p)?))) {
                Some((path, text)) => {
                    // Only the live conversation: a rewound turn's question is not open.
                    let live = super::chain::open(path).ok();
                    let mut p = parse_live(&text, tools, |uuid| {
                        live.as_ref().is_none_or(|ix| ix.get().shows(uuid))
                    });
                    if shown {
                        p.shown = super::shown::read(path, |uuid| {
                            live.as_ref().is_none_or(|ix| ix.get().shows(uuid))
                        })
                        .unwrap_or_default();
                    }
                    let last = super::last::end_of(&text, |uuid| {
                        live.as_ref().is_some_and(|ix| ix.get().shows(uuid))
                    });
                    p.last = last.map(|l| LastMessage {
                        id: l.id,
                        text: redact(&l.text),
                        shown: Vec::new(),
                    });
                    p.transcript = true;
                    p
                }
                None => Peek::default(),
            };
            let unwritten = state.as_ref().zip(path.as_deref());
            let unwritten = unwritten.and_then(|(s, p)| super::unwritten::of_session(s, p));
            if let Some(u) = unwritten.filter(|u| dialogs_seen.stays(u)) {
                peek.question = Some(u.question());
            }
            if let Some((q, path)) = peek.question.as_ref().zip(path.as_deref()) {
                let live = super::chain::open(path).ok();
                peek.belongs = super::belongs::read(path, q, |uuid| {
                    live.as_ref().is_none_or(|ix| ix.get().shows(uuid))
                })
                .unwrap_or_default();
            } else if let Some((l, path)) =
                peek.last.as_mut().zip(path.as_deref()).filter(|_| shown)
            {
                let live = super::chain::open(path).ok();
                l.shown = super::belongs::with_message(path, &l.text, |uuid| {
                    live.as_ref().is_none_or(|ix| ix.get().shows(uuid))
                })
                .unwrap_or_default();
            }
            if shown && peek.question.is_none() {
                peek.wrote = (peek.last.is_some() || peek.asks.is_some()).then(|| {
                    let w = crate::fleet::wrote::Wrote::of_peek(&peek);
                    PeekWrote {
                        asks: w.asks,
                        line: w.line,
                        choices: w.choices,
                        rest: w.rest,
                    }
                });
            }
            peek.suggested_reply = state
                .as_ref()
                .and_then(|s| s.get("suggestedReply"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(redact);
            peek
        })
        .await?;
        peek.session_id = session_id.to_owned();
        peek.attached = attached(&self.resolved_config_dir(), &job_id, session_id).await;
        Ok(peek)
    }
}

/// Whether `want` is the id of the dialog that job `job_id` of `session_id` has open now, or it is
/// empty and none is; or that of its open plan (whether words may go there is the guard's to say). Read from the files, for right before words go there. In doubt, no.
pub(super) fn dialog_is(config_dir: &Path, session_id: &str, job_id: &str, want: &str) -> bool {
    let state = read_state(config_dir, job_id);
    let path = transcript_path(config_dir, session_id, state.as_ref());
    let Some((path, text)) = path.and_then(|p| read_tail(&p).map(|t| (p, t))) else {
        return false;
    };
    let live = super::chain::open(&path).ok();
    let peek = parse_live(&text, 1, |uuid| {
        live.as_ref().is_none_or(|ix| ix.get().shows(uuid))
    });
    if !want.is_empty() && plans(&path).is_some_and(|p| p.open.iter().any(|(id, _)| id == want)) {
        return true;
    }
    if is_stand_in(want) {
        return waits_at((config_dir, session_id, job_id), want);
    }
    match peek.question {
        Some(q) => q.tool_use_id == want,
        None => {
            let of = |k: &str| state.as_ref().and_then(|s| s.get(k)?.as_str());
            let running = (peek.tools.last()).is_some_and(|t| t.status == ToolStatus::Running);
            // One the transcript doesn't have yet, or a permission prompt: by its words, or a tool
            // that runs while the session waits.
            want.is_empty()
                && !of("needs").is_some_and(prompts)
                && !(running && of("state") == Some("blocked"))
        }
    }
}

/// Whether the question dialog `want` is the only one open in job `job_id` of `session_id`, and what
/// that waits at now by Claude Code's word: nothing is open in front of it. In doubt, no. One that is
/// not in the transcript has to have one question: the words would close it with the others unanswered.
pub(super) fn waits_at((config_dir, session_id, job_id): (&Path, &str, &str), want: &str) -> bool {
    let state = read_state(config_dir, job_id);
    let needs = state.as_ref().and_then(|s| s.get("needs")?.as_str());
    if !needs.is_some_and(crate::fleet::dialog::is_line) {
        return false;
    }
    let rows = transcript_path(config_dir, session_id, state.as_ref()).and_then(|p| dialogs(&p));
    let (Some(rows), Some(state)) = (rows, state) else {
        return false;
    };
    match &rows.open[..] {
        [(id, _)] => id == rows.real(want),
        [] => super::unwritten::open(&state, &rows)
            .is_some_and(|u| u.id == want && u.raw.as_array().is_some_and(|q| q.len() == 1)),
        _ => false,
    }
}

/// The question dialogs in a transcript's end.
#[derive(Clone, Debug, Default)]
pub struct DialogRows {
    /// Those with no answer yet: their ids and questions, as the tool was called with.
    pub open: Vec<(String, Value)>,
    pub done: Vec<DialogDone>,
    /// The transcript's name.
    pub(super) of: String,
    /// The id each had while it was not written ([`super::unwritten`]), and its own.
    stood_in: Vec<(String, String)>,
}

impl DialogRows {
    /// The id of the call that `id` is: another one only where that stood in for it.
    pub fn real<'a>(&'a self, id: &'a str) -> &'a str {
        let its = self.stood_in.iter().rfind(|(before, _)| before == id);
        its.map_or(id, |(_, id)| id)
    }

    /// The id that the call `id` went by while it was not written.
    pub fn stood_in_for(&self, id: &str) -> Option<&str> {
        let its = self.stood_in.iter().rfind(|(_, its)| its == id);
        its.map(|(before, _)| before.as_str())
    }
}

/// A dialog that is over.
#[derive(Clone, Debug)]
pub struct DialogDone {
    pub id: String,
    /// Its questions, as the tool was called with.
    pub raw: Value,
    /// When that was (Unix ms).
    pub at: Option<u64>,
    pub(crate) failed: bool,
    /// Its result's text.
    pub(crate) said: String,
    /// What each question was answered, by its text.
    answers: Option<serde_json::Map<String, Value>>,
}

impl DialogDone {
    /// Whether it was `given`, for sure, that answered it: an answer sent a second time was not
    /// too late. An image is saved under another name each time.
    pub fn was(&self, given: &crate::fleet::dialog::Given) -> bool {
        let bare = |v: &Value| {
            let text = v.as_str().unwrap_or_default();
            let without = text.split("[Image: source: ").enumerate();
            let parts = without.map(|(i, p)| match p.split_once(']') {
                Some((_, rest)) if i > 0 => rest.trim(),
                _ => p.trim(),
            });
            parts.collect::<String>()
        };
        let all = |m: &serde_json::Map<String, Value>| {
            let all = m.iter().map(|(k, v)| (k.clone(), bare(v)));
            all.filter(|(_, v)| !v.is_empty())
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        (self.answers.as_ref()).is_some_and(|a| all(a) == all(&given.answers))
    }

    /// Whether it was closed with `message` ([`crate::fleet::dialog::closed`]) and not answered.
    pub fn closed_with(&self, message: &str) -> bool {
        use super::arrived::even;
        self.failed && self.answers.is_none() && even(&self.said).contains(&even(message))
    }

    /// Whether `text` answered it, given to it as a whole.
    pub fn took(&self, text: &str) -> bool {
        let text = super::arrived::letters(text);
        let all = self.answers.iter().flatten();
        let mut said = all.filter_map(|(_, v)| v.as_str());
        said.any(|v| super::arrived::letters(v) == text)
    }

    /// Whether it was `given` that answered it.
    pub fn is(&self, given: &crate::fleet::dialog::Given) -> bool {
        let trimmed = |m: &serde_json::Map<String, Value>| {
            let said = |v: &Value| v.as_str().unwrap_or_default().trim().to_owned();
            let all = m.iter().map(|(k, v)| (k.clone(), said(v)));
            let all: std::collections::BTreeMap<_, _> =
                all.filter(|(_, v)| !v.is_empty()).collect();
            all
        };
        match &self.answers {
            Some(a) => trimmed(a) == trimmed(&given.answers),
            None => !self.failed,
        }
    }
}

/// The question dialogs of the live conversation in the transcript at `path`. A dialog the owner
/// wrote after (the session was stopped at it, and goes on without it) is not open.
pub fn dialogs(path: &Path) -> Option<DialogRows> {
    dialogs_of(path, crate::fleet::dialog::TOOL)
}

/// The plans that wait or waited to be approved, as [`dialogs`]: each with its text in place of the
/// questions.
pub fn plans(path: &Path) -> Option<DialogRows> {
    dialogs_of(path, super::arrived::PLAN)
}

/// The id of the one open plan of `rows` ([`plans`]) that says `text`.
pub fn only_plan(rows: &DialogRows, text: &str) -> Option<String> {
    let mut open = (rows.open.iter()).filter(|(_, plan)| plan.as_str() == Some(text));
    match (open.next(), open.next()) {
        (Some((id, _)), None) => Some(id.clone()),
        _ => None,
    }
}

/// [`dialogs`], of the calls of `tool`.
fn dialogs_of(path: &Path, tool: &str) -> Option<DialogRows> {
    let asks = match tool {
        super::arrived::PLAN => "/input/plan",
        _ => "/input/questions",
    };
    let text = read_tail(path)?;
    let live = super::chain::open(path).ok();
    let mut out = DialogRows {
        of: path.file_stem()?.to_string_lossy().into_owned(),
        ..DialogRows::default()
    };
    for line in text.lines() {
        if !line.contains(tool) && !line.contains("\"tool_result\"") && !line.contains("\"human\"")
        {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // What was sent to the model has the answer too, without what was picked, and can come first.
        let kind = row.get("type").and_then(Value::as_str);
        if kind.is_some_and(|k| k.starts_with("api-request")) {
            continue;
        }
        let shown = |uuid: &str| live.as_ref().is_none_or(|ix| ix.get().shows(uuid));
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || !(row.get("uuid").and_then(Value::as_str)).is_none_or(shown)
        {
            continue;
        }
        if row.pointer("/origin/kind").and_then(Value::as_str) == Some("human") {
            out.open.clear();
        }
        let content = row.pointer("/message/content").and_then(Value::as_array);
        for c in content.into_iter().flatten() {
            let of = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
            match of("type") {
                "tool_use" if of("name") == tool => {
                    let questions = c.pointer(asks).cloned().unwrap_or_default();
                    let same = |d: &&DialogDone| same(&d.raw, &questions);
                    let before = out.done.iter().rfind(same).map(|d| d.id.as_str());
                    let stood_in = super::unwritten::stand_in(&out.of, &questions, before);
                    out.stood_in.push((stood_in, of("id").to_owned()));
                    out.open.push((of("id").to_owned(), questions));
                }
                "tool_result" => {
                    let id = of("tool_use_id");
                    let Some(at) = out.open.iter().position(|(open, _)| open == id) else {
                        continue;
                    };
                    let (_, raw) = out.open.remove(at);
                    out.done.push(DialogDone {
                        id: id.to_owned(),
                        raw,
                        at: written_at(&row),
                        failed: c.get("is_error").and_then(Value::as_bool) == Some(true),
                        said: super::arrived::said(&c["content"]),
                        answers: row
                            .pointer("/toolUseResult/answers")
                            .and_then(Value::as_object)
                            .cloned(),
                    });
                }
                _ => {}
            }
        }
    }
    Some(out)
}

/// The rows of one call in a transcript's end: the same tool with the same input.
#[derive(Debug, Default)]
pub struct CallRows {
    /// How many have no result yet.
    pub open: usize,
    pub done: Vec<CallDone>,
    /// The ids of the calls the owner turned down that aren't in what was read: any could be this one.
    pub lost: Vec<String>,
}

/// A call with its result.
#[derive(Debug)]
pub struct CallDone {
    pub id: String,
    /// When its result was written, in ms, where the row says so.
    pub at: Option<u64>,
    pub failed: bool,
    /// The result's text.
    pub text: String,
}

impl CallDone {
    /// Whether the owner turned it down in the session: what Claude Code (2.1.358) writes then.
    pub fn refused(&self) -> bool {
        self.failed && self.text.starts_with("The user doesn't want to ")
    }
}

/// The calls of `tool` with `input` in the end of the transcript at `path`: all since it was `since`
/// bytes long, and some before. Claude Code may write a call only once it is over.
pub fn calls(path: &Path, tool: &str, input: &Value, since: u64) -> Option<CallRows> {
    let text = read_since(path, since)?;
    let mut open: Vec<String> = Vec::new();
    let (mut done, mut lost) = (Vec::new(), Vec::new());
    let mut others = HashSet::new();
    for line in text.lines() {
        if !line.contains("\"tool_use\"") && !line.contains("\"tool_result\"") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let content = row.pointer("/message/content").and_then(Value::as_array);
        for c in content.into_iter().flatten() {
            let of = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
            match of("type") {
                "tool_use" if of("name") == tool && c.get("input") == Some(input) => {
                    open.push(of("id").to_owned());
                }
                "tool_use" => drop(others.insert(of("id").to_owned())),
                "tool_result" if !others.contains(of("tool_use_id")) => {
                    let said = c.get("content");
                    let parts = said.and_then(Value::as_array).into_iter().flatten();
                    let parts = parts.filter_map(|p| p.get("text")?.as_str());
                    let text = said.and_then(Value::as_str).into_iter().chain(parts);
                    let of = CallDone {
                        id: of("tool_use_id").to_owned(),
                        at: written_at(&row),
                        failed: c.get("is_error").and_then(Value::as_bool) == Some(true),
                        text: text.collect(),
                    };
                    match open.iter().position(|id| *id == of.id) {
                        Some(at) => {
                            open.remove(at);
                            done.push(of);
                        }
                        None if of.refused() => lost.push(of.id),
                        None => {}
                    }
                }
                _ => {}
            }
        }
    }
    Some(CallRows {
        open: open.len(),
        done,
        lost,
    })
}

pub(super) fn read_state(config_dir: &Path, job_id: &str) -> Option<Value> {
    let job = super::jobfiles::job_path(config_dir, job_id)?;
    serde_json::from_str(&std::fs::read_to_string(job.join("state.json")).ok()?).ok()
}

/// The job whose `state.json` names `session_id`, from the job files alone (no `claude` run):
/// as its stable `sessionId`, as the transcript it runs now (`resumeSessionId`) or as one it ran
/// before a move, so any id of a resumed session finds it.
pub(super) fn job_for_session(config_dir: &Path, session_id: &str) -> Option<String> {
    session_job(config_dir, session_id).map(|(job, _)| job)
}

/// The id the fleet reports `session_id` under: the stable `sessionId` of the job that names it
/// ([`job_for_session`]), `None` when no job here does.
pub fn canonical_session(config_dir: &Path, session_id: &str) -> Option<String> {
    session_job(config_dir, session_id).map(|(_, sid)| sid)
}

/// [`job_for_session`] and the id the session is reported under: the job's stable `sessionId`,
/// or `session_id` itself for a job that resumed onto it from an id another job owns
/// ([`super::state::owner`]), as the listing does.
fn session_job(config_dir: &Path, session_id: &str) -> Option<(String, String)> {
    if session_id.is_empty() {
        return None;
    }
    let mut jobs: Vec<(String, super::state::JobState)> = Vec::new();
    for entry in std::fs::read_dir(config_dir.join("jobs")).ok()?.flatten() {
        let id = entry.file_name().to_string_lossy().into_owned();
        if !super::jobfiles::valid_job_id(&id) {
            continue;
        }
        if let Some(job) = super::state::read(config_dir, &id) {
            jobs.push((id, job));
        }
    }
    jobs.sort_by(|a, b| a.0.cmp(&b.0));
    let owner_of = |sid: &str| {
        super::state::owner(
            sid,
            jobs.iter()
                .filter(|(_, j)| j.session_id.as_deref() == Some(sid))
                .map(|(id, _)| id.as_str()),
        )
        .map(str::to_owned)
    };
    // A job whose own id it is wins over one that resumed onto it.
    if let Some(job) = owner_of(session_id) {
        return Some((job, session_id.to_owned()));
    }
    // Then one that runs it now, then one that ran it before it moved here.
    let (job, state) = jobs
        .iter()
        .find(|(_, j)| j.resume_session_id.as_deref() == Some(session_id))
        .or_else(|| jobs.iter().find(|(_, j)| j.names(session_id)))?;
    let reported = match &state.session_id {
        Some(stable) if owner_of(stable).as_deref() == Some(job.as_str()) => stable.clone(),
        _ => session_id.to_owned(),
    };
    Some((job.clone(), reported))
}

/// The transcript the job file names now, `None` when the file can't be read (Claude Code may be
/// rewriting it) or names none: a live tail then keeps the file it has.
pub fn named_transcript(config_dir: &Path, job_id: &str, session_id: &str) -> Option<PathBuf> {
    let state = read_state(config_dir, job_id)?;
    transcript_path(config_dir, session_id, Some(&state))
}

/// `linkScanPath` from the job, else `projects/*/<id>.jsonl` for the transcript the job runs now
/// (`resumeSessionId`), then for `session_id`.
pub(super) fn transcript_path(
    config_dir: &Path,
    session_id: &str,
    state: Option<&Value>,
) -> Option<PathBuf> {
    if let Some(p) = state
        .and_then(|s| s.get("linkScanPath"))
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file())
    {
        return Some(p);
    }
    let resumed = state
        .and_then(|s| s.get("resumeSessionId"))
        .and_then(Value::as_str);
    resumed
        .into_iter()
        .chain([session_id])
        .find_map(|id| project_transcript(config_dir, id))
}

/// `projects/*/<id>.jsonl`, for an id that can't leave the folder.
fn project_transcript(config_dir: &Path, id: &str) -> Option<PathBuf> {
    if !super::jobfiles::valid_job_id(id) {
        return None;
    }
    let file = format!("{id}.jsonl");
    std::fs::read_dir(config_dir.join("projects"))
        .ok()?
        .flatten()
        .map(|e| e.path().join(&file))
        .find(|p| p.is_file())
}

/// What the session of `transcript` said last, redacted, oldest first: all since its owner's last
/// message, or else its last message.
pub(crate) fn last_said(transcript: &Path) -> Vec<String> {
    let peek = read_tail(transcript).map(|t| parse(&t, 1));
    let peek = peek.unwrap_or_default();
    match peek.said.is_empty() {
        true => peek.last_text.into_iter().collect(),
        false => peek.said,
    }
}

pub(in crate::fleet) fn read_tail(path: &Path) -> Option<String> {
    read_since(path, u64::MAX)
}

/// The end of the file at `path`, as it was when that was `since` bytes long, and all that came after.
fn read_since(path: &Path, since: u64) -> Option<String> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(len.min(since).saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// What a view is shown in place of a credential.
pub const HIDDEN: &str = "•••";

/// `s` with credentials masked ([`crate::redact`]).
pub fn redact(s: &str) -> String {
    redact_prefix(s, usize::MAX)
}

/// The start of [`redact`]`(s)`: all of it when that is at most `max` bytes, else a prefix of it
/// longer than `max` ([`crate::redact::redact_prefix`]).
pub fn redact_prefix(s: &str, max: usize) -> String {
    crate::redact::redact_prefix(s, HIDDEN, max)
}

pub(super) fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn basename(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map_or_else(|| p.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Short tool name and a one-line, redacted summary of its input.
fn summarize(name: &str, input: &Value) -> (String, String) {
    let s = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
    let short = name.rsplit("__").next().unwrap_or(name).to_owned();
    let summary = match name {
        "Bash" if !s("description").is_empty() => s("description").to_owned(),
        "Bash" => {
            let first = s("command").lines().next().unwrap_or("");
            match (first.starts_with("cd "), first.find("&& ")) {
                (true, Some(i)) => first[i + 3..].to_owned(),
                _ => first.to_owned(),
            }
        }
        "Read" | "Edit" | "Write" | "NotebookEdit" => basename(if s("file_path").is_empty() {
            s("notebook_path")
        } else {
            s("file_path")
        }),
        "Grep" | "Glob" => s("pattern").to_owned(),
        "Agent" | "Task" => s("description").to_owned(),
        "Skill" => s("skill").to_owned(),
        "WebFetch" => s("url").to_owned(),
        "WebSearch" => s("query").to_owned(),
        "AskUserQuestion" => input
            .pointer("/questions/0/question")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        _ => String::new(),
    };
    (short, cut(&redact(&one_line(&summary)), 90))
}

const IMAGE_EXT: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// Absolute local image paths `text` links or names, in order, without repeats.
pub fn local_images(text: &str, found: &mut Vec<String>) {
    for raw in text.split(|c: char| c.is_whitespace() || "()[]<>`'\"|,".contains(c)) {
        let p = raw.strip_prefix("file://").unwrap_or(raw);
        let lower = p.to_ascii_lowercase();
        if !p.starts_with('/') || !IMAGE_EXT.iter().any(|e| lower.ends_with(e)) {
            continue;
        }
        let p = p.replace("%20", " ");
        if !found.contains(&p) && found.len() < MAX_IMAGES {
            found.push(p);
        }
    }
}

/// The questions of a dialog called with `input`, as views are shown them.
pub fn questions(input: &Value) -> Vec<Question> {
    parse_question(input)
}

fn parse_question(input: &Value) -> Vec<Question> {
    let Some(qs) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    qs.iter()
        .map(|q| {
            let s = |k: &str| q.get(k).and_then(Value::as_str).map(redact);
            Question {
                question: s("question").unwrap_or_default(),
                header: s("header"),
                multi_select: q
                    .get("multiSelect")
                    .or_else(|| q.get("multi_select"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|os| {
                        os.iter()
                            .map(|o| QuestionOption {
                                label: o
                                    .get("label")
                                    .and_then(Value::as_str)
                                    .map(redact)
                                    .unwrap_or_default(),
                                description: o
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(redact),
                                preview: o
                                    .get("preview")
                                    .and_then(Value::as_str)
                                    .filter(|p| !p.trim().is_empty())
                                    .map(|p| cut(&redact(p), MAX_PREVIEW)),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// A dialog the transcript opens.
struct Dialog {
    id: String,
    questions: Vec<Question>,
    /// Its questions word for word, as its answers name them.
    names: Vec<String>,
    at: Option<u64>,
    /// When the message was written that it follows directly, where that asks the same.
    lead: Option<u64>,
}

impl Dialog {
    fn opened(id: String, input: &Value, at: Option<u64>, lead: Option<(u64, String)>) -> Dialog {
        let questions = parse_question(input);
        let lead = lead.filter(|(_, text)| reads_as(text, &questions));
        let asked = input.get("questions").and_then(Value::as_array);
        let name = |q: &Value| {
            let name = q.get("question").and_then(Value::as_str);
            name.unwrap_or_default().to_owned()
        };
        Dialog {
            id,
            questions,
            names: (asked.into_iter().flatten()).map(name).collect(),
            at,
            lead: lead.map(|(at, _)| at),
        }
    }

    /// Those of its questions the owner answered, by its `result` in the transcript's `row`: none
    /// when it was turned down, cancelled or left until it timed out, and none of several where the
    /// result doesn't say which. In doubt, none.
    fn answered(&self, row: &Value, result: &Value) -> Vec<Question> {
        /// How Claude Code tells the session of an answer.
        const ANSWERED: [&str; 2] = ["The user answered", "Your questions have been answered"];
        if result.get("is_error").and_then(Value::as_bool) == Some(true) {
            return Vec::new();
        }
        if let Some(given) = row
            .pointer("/toolUseResult/answers")
            .and_then(Value::as_object)
        {
            // Words of the owner's own are there too, as the question's answer.
            let said = |name: &String| match given.get(name) {
                Some(Value::String(s)) => !s.trim().is_empty(),
                Some(Value::Array(a)) => !a.is_empty(),
                _ => false,
            };
            let all = self.questions.iter().zip(&self.names);
            return all
                .filter(|(_, name)| said(name))
                .map(|(q, _)| q.clone())
                .collect();
        }
        let content = result.get("content");
        let text = content
            .and_then(Value::as_str)
            .or_else(|| content?.pointer("/0/text")?.as_str());
        let told = text.is_some_and(|t| ANSWERED.iter().any(|a| t.starts_with(a)));
        match self.questions.as_slice() {
            [q] if told => vec![q.clone()],
            _ => Vec::new(),
        }
    }
}

/// What a dialog was answered with, by the result in the transcript's `row`.
fn answer_words(row: &Value) -> Vec<&str> {
    let given = row.pointer("/toolUseResult/answers");
    let given = given.and_then(Value::as_object).into_iter().flatten();
    let each = given.flat_map(|(_, v)| match v {
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        v => v.as_str().into_iter().collect::<Vec<_>>(),
    });
    each.collect()
}

/// When a row was written (Unix ms).
pub(super) fn written_at(row: &Value) -> Option<u64> {
    super::state::parse_iso_ms(row.get("timestamp")?.as_str()?)
}

/// The first text of a message row, a plain string or its first block.
pub(super) fn first_text(row: &Value) -> &str {
    let content = row.pointer("/message/content");
    content
        .and_then(Value::as_str)
        .or_else(|| content?.pointer("/0/text")?.as_str())
        .unwrap_or_default()
}

/// Parse transcript lines (main thread only) into a peek with the last `max_tools` tool calls.
pub fn parse(text: &str, max_tools: usize) -> Peek {
    parse_live(text, max_tools, |_| true)
}

/// [`parse`], reading only the rows whose uuid `keep` accepts (rows without one are read).
pub fn parse_live(text: &str, max_tools: usize, mut keep: impl FnMut(&str) -> bool) -> Peek {
    let mut pending: Vec<Dialog> = Vec::new();
    let mut answered: HashSet<String> = HashSet::new();
    let mut tools: Vec<(String, ToolCall)> = Vec::new();
    let mut said: Vec<String> = Vec::new();
    let mut said_ats: Vec<Option<u64>> = Vec::new();
    let mut said_in: Vec<Option<String>> = Vec::new();
    let mut asks: Option<AskingMessage> = None;
    // The folder it was in for that, for each open dialog and for its last text.
    let mut asks_in: Option<String> = None;
    let mut dialogs_in: HashMap<String, Option<String>> = HashMap::new();
    let mut last_in: Option<String> = None;
    let mut last_text: Option<String> = None;
    let mut last_user_at: Option<u64> = None;
    let mut asked_at: Option<u64> = None;
    let mut answered_at: Option<u64> = None;
    let mut owner_said: Option<OwnerWords> = None;
    let owner = |text: &str, row: &Value| {
        let at = written_at(row).filter(|_| !is_pooltimes(text) && !text.trim().is_empty())?;
        // The pictures of an answer from here are no words of it: it is known by what was sent.
        let words = super::transcript::split_reply_images(text);
        let text = words.as_ref().map_or(text, |(words, _)| words);
        let text = cut(&redact(text.trim()), MAX_OWNER);
        Some(OwnerWords { text, at })
    };
    // How many of `said` came before that answer.
    let mut settled = 0;
    // The message just written, with nothing after it yet, and those that led into a dialog
    // with what they ask.
    let mut lead: Option<(u64, String)> = None;
    let mut asked_in_dialog: Vec<u64> = Vec::new();
    for line in text.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        if let Some(uuid) = row.get("uuid").and_then(Value::as_str) {
            if !keep(uuid) {
                continue;
            }
        }
        let kind = row.get("type").and_then(Value::as_str);
        if kind == Some("user")
            && row.pointer("/origin/kind").and_then(Value::as_str) == Some("human")
        {
            // The removed Assistant asking for something is not the owner typing.
            if let Some(words) = owner(first_text(&row), &row) {
                owner_said = Some(words);
            }
            let last = if is_ask(first_text(&row)) {
                &mut asked_at
            } else {
                &mut last_user_at
            };
            if let Some(t) = written_at(&row) {
                *last = Some(last.map_or(t, |l| l.max(t)));
            }
            said.clear();
            said_ats.clear();
            said_in.clear();
            settled = 0;
            asks = None;
            asked_in_dialog.clear();
        }
        if kind == Some("user") {
            lead = None;
        }
        let Some(content) = row.pointer("/message/content").and_then(Value::as_array) else {
            continue;
        };
        let assistant = kind == Some("assistant");
        let folder = || {
            let cwd = row.get("cwd").and_then(Value::as_str)?;
            let cwd = cwd.trim_end_matches('/');
            (!cwd.is_empty()).then(|| from_home(cwd, cwd))
        };
        for c in content {
            match c.get("type").and_then(Value::as_str) {
                Some("text") if assistant => {
                    let t = c.get("text").and_then(Value::as_str).unwrap_or("").trim();
                    if !t.is_empty() {
                        let t = cut(&redact(t), MAX_TEXT);
                        last_text = Some(t.clone());
                        last_in = folder();
                        let at = written_at(&row);
                        if !owner_questions(std::slice::from_ref(&t)).is_empty() {
                            asks = Some(AskingMessage {
                                text: t.clone(),
                                at,
                            });
                            asks_in = folder();
                        }
                        lead = at.map(|at| (at, t.clone()));
                        said.push(t);
                        said_ats.push(at);
                        said_in.push(folder());
                    }
                }
                Some("tool_use") if assistant => {
                    let name = c.get("name").and_then(Value::as_str).unwrap_or("?");
                    let id = c.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                    let input = c.get("input").unwrap_or(&Value::Null);
                    let lead = lead.take();
                    if name == "AskUserQuestion" {
                        let at = written_at(&row);
                        dialogs_in.insert(id.clone(), folder());
                        pending.push(Dialog::opened(id.clone(), input, at, lead));
                    }
                    let (name, summary) = summarize(name, input);
                    tools.push((
                        id,
                        ToolCall {
                            name,
                            summary,
                            status: ToolStatus::Running,
                        },
                    ));
                }
                Some("tool_result") => {
                    let id = c.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                    answered.insert(id.to_owned());
                    let failed = c.get("is_error").and_then(Value::as_bool) == Some(true);
                    if let Some(d) = pending.iter().find(|d| d.id == id) {
                        let mut given = d.answered(&row, c);
                        let words = answer_words(&row);
                        if words.iter().any(|w| is_ask(w)) {
                            // The removed Assistant asking for something, through the dialog: no answer.
                            asked_at = asked_at.max(written_at(&row));
                            given.clear();
                        } else if !given.is_empty() {
                            owner_said = owner(&words.join(", "), &row).or(owner_said);
                        }
                        // Unless the text still asks something that was not answered there.
                        if !given.is_empty() {
                            let mut open = asked_of_dialog(&said[settled..], &given);
                            // But for what an earlier dialog asked.
                            let at = |i: usize| said_ats[settled + i];
                            open.retain(|(i, _)| {
                                at(*i).is_none_or(|at| !asked_in_dialog.contains(&at))
                            });
                            let newest = match (open.last(), &asks) {
                                (Some((_, its)), _) => *its,
                                (None, Some(m)) => asked_by(&m.text, &given),
                                (None, None) => true,
                            };
                            let its: Vec<u64> = (open.iter())
                                .filter(|(_, its)| *its)
                                .filter_map(|(i, _)| at(*i))
                                .collect();
                            let older = open.iter().rfind(|(_, its)| !its).map(|(i, _)| *i);
                            match older.filter(|_| newest && !its.is_empty()) {
                                // An older question waits on: only what was answered is over.
                                Some(i) => {
                                    asks = Some(AskingMessage {
                                        text: said[settled + i].clone(),
                                        at: at(i),
                                    });
                                    asks_in = said_in[settled + i].clone();
                                    asked_in_dialog.extend(its);
                                }
                                None if newest => {
                                    answered_at = answered_at.max(written_at(&row));
                                    settled = said.len();
                                    asks = None;
                                }
                                None => {}
                            }
                        }
                        if !given.is_empty() && given.len() == d.questions.len() {
                            asked_in_dialog.extend(d.lead);
                        }
                    }
                    if let Some((_, t)) = tools.iter_mut().rev().find(|(tid, _)| tid == id) {
                        t.status = if failed {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Ok
                        };
                    }
                }
                _ => {}
            }
        }
    }
    let question = pending
        .into_iter()
        .rev()
        .find(|d| !answered.contains(&d.id));
    asked_in_dialog.extend(question.as_ref().and_then(|d| d.lead));
    let folder = match (&question, &asks) {
        (Some(d), _) => dialogs_in.remove(&d.id).flatten(),
        (None, Some(_)) => asks_in,
        (None, None) => last_in,
    };
    let question = question.map(|d| OpenQuestion {
        tool_use_id: d.id,
        questions: d.questions,
        at: d.at,
    });
    let skip = tools.len().saturating_sub(max_tools);
    let skip_said = said.len().saturating_sub(MAX_SAID);
    let said: Vec<String> = said.into_iter().skip(skip_said).collect();
    let said_ats: Vec<Option<u64>> = said_ats.into_iter().skip(skip_said).collect();
    let kept = asks.as_ref().and_then(|a| a.at);
    asked_in_dialog.retain(|at| kept == Some(*at) || said_ats.contains(&Some(*at)));
    // An answered one that led into its dialog is there twice.
    asked_in_dialog.dedup();
    let mut images = Vec::new();
    for t in &said {
        local_images(t, &mut images);
    }
    Peek {
        question,
        last_text,
        said,
        said_at: said_ats.last().copied().flatten(),
        said_ats,
        asks,
        tools: tools.into_iter().skip(skip).map(|(_, t)| t).collect(),
        images,
        last_user_at,
        asked_at,
        answered_at,
        owner_said,
        asked_in_dialog,
        folder,
        ..Peek::default()
    }
}

/// Whether a `claude attach` for this job (or session) of the profile in `config_dir` runs on
/// this machine: a terminal, or a fleet view over ssh, has the session open. Job ids are only
/// unique within a profile, so a job id matches only an attach running in this profile (per
/// its `CLAUDE_CONFIG_DIR`, `~/.claude` without one); a session id matches anywhere.
async fn attached(config_dir: &Path, job_id: &str, session_id: &str) -> bool {
    attached_known(config_dir, job_id, session_id)
        .await
        .unwrap_or(false)
}

/// [`attached`]; `None` when the processes can't be listed now.
pub(super) async fn attached_known(
    config_dir: &Path,
    job_id: &str,
    session_id: &str,
) -> Option<bool> {
    // `e`: each command line followed by its environment (only this user's processes).
    let out = tokio::process::Command::new("ps")
        .args(["axeww", "-o", "command"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let default = crate::config::home_dir()
        .unwrap_or_default()
        .join(".claude");
    match tokio::time::timeout(std::time::Duration::from_secs(5), out).await {
        Ok(Ok(o)) if o.status.success() => Some(attached_in(
            &String::from_utf8_lossy(&o.stdout),
            config_dir,
            &default,
            job_id,
            session_id,
        )),
        _ => None,
    }
}

/// [`attached`] on `ps axeww -o command` output.
fn attached_in(
    ps: &str,
    config_dir: &Path,
    default_dir: &Path,
    job_id: &str,
    session_id: &str,
) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches('/').to_owned();
    let ours = norm(config_dir);
    ps.lines().any(|line| {
        let Some(target) = attach_targets(line).into_iter().next() else {
            return false;
        };
        if target == session_id {
            return true;
        }
        let dir = line
            .split_whitespace()
            .filter_map(|w| w.strip_prefix("CLAUDE_CONFIG_DIR="))
            .rfind(|d| !d.is_empty())
            .map_or_else(|| norm(default_dir), |d| norm(Path::new(d)));
        target == job_id && dir == ours
    })
}

/// The targets of every `… claude … attach <target>` command line in `ps` output.
pub fn attach_targets(ps: &str) -> Vec<String> {
    ps.lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let at = words.iter().position(|w| *w == "attach")?;
            let claude = words[..at].iter().any(|w| basename(w).contains("claude"));
            let target = words.get(at + 1)?.trim_matches(|c| c == '\'' || c == '"');
            (claude && !target.is_empty()).then(|| target.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::ask::LEAD;
    use serde_json::json;

    #[test]
    fn a_rewound_turns_question_is_not_open() {
        use crate::fleet::claude::chain::{self, sample as b};
        let mut rows = b::branched();
        // The rewound turn asked a question that was never answered.
        rows.insert(
            17,
            b::assistant(
                24,
                23,
                "m9",
                json!([{"type": "tool_use", "id": "toolu_q", "name": "AskUserQuestion", "input": {"questions": [{"question": "Which one?", "options": []}]}}]),
            ),
        );
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let text = b::jsonl(&rows);
        std::fs::write(&p, &text).unwrap();
        assert!(
            parse(&text, 12).question.is_some(),
            "read whole, it looks open"
        );
        let ix = chain::open(&p).unwrap();
        let peek = parse_live(&text, 12, |u| ix.get().shows(u));
        assert!(peek.question.is_none());
        assert_eq!(peek.last_text.as_deref(), Some("live answer"));
    }

    fn line(v: Value) -> String {
        v.to_string()
    }

    fn human(text: &str, ts: &str) -> String {
        line(
            json!({"type": "user", "origin": {"kind": "human"}, "timestamp": ts,
                    "message": {"content": [{"type": "text", "text": text}]}}),
        )
    }

    fn says(text: &str) -> String {
        line(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}}))
    }

    fn tool(id: &str, name: &str, input: Value) -> String {
        line(json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": id, "name": name, "input": input}]}}))
    }

    fn result(id: &str, error: bool) -> String {
        line(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "is_error": error, "content": "SECRET OUTPUT"}]}}))
    }

    fn ask(id: &str) -> String {
        tool(
            id,
            "AskUserQuestion",
            json!({"questions": [{"question": "Ship it?", "header": "Ship", "multiSelect": false,
                "options": [{"label": "Yes (Recommended)", "description": "go"}, {"label": "No"}]}]}),
        )
    }

    #[test]
    fn a_question_stays_in_the_peek_however_much_is_said_after_it() {
        let row = |n: usize, kind: &str, text: &str| {
            serde_json::json!({
                "type": kind, "origin": {"kind": "human"},
                "timestamp": format!("2026-12-01T10:{n:02}:00Z"),
                "message": {"role": kind, "content": [{"type": "text", "text": text}]},
            })
            .to_string()
        };
        const ASK: &str = "Drawn: [Voice](/w/voice.png)\n\nAre you happy with the screens?";
        let mut rows = vec![row(1, "user", "Draw it."), row(2, "assistant", ASK)];
        rows.extend((3..40).map(|n| row(n, "assistant", &format!("Step {n} is done."))));
        let p = parse(&rows.join("\n"), 5);
        let at = |n: usize| super::super::state::parse_iso_ms(&format!("2026-12-01T10:{n:02}:00Z"));
        assert!(!p.said.iter().any(|s| s == ASK), "{}", p.said.len());
        let asks = p.asks.unwrap();
        assert_eq!((asks.text.as_str(), asks.at), (ASK, at(2)));
        assert_eq!(p.said_at, at(39));
        // The owner wrote since: it is answered.
        rows.push(row(41, "user", "Yes."));
        let p = parse(&rows.join("\n"), 5);
        assert_eq!((p.asks, p.said_at), (None, None));
    }

    #[test]
    fn open_question_said_and_last_typed() {
        let text = [
            says("before your message"),
            human("do it", "2026-12-01T10:00:00Z"),
            says("Mock at /tmp/mock.png and /tmp/mock.png, see file:///Users/me/a%20b.jpg"),
            ask("q1"),
        ]
        .join("\n");
        let p = parse(&text, 12);
        let q = p.question.expect("open question");
        assert_eq!(q.tool_use_id, "q1");
        assert_eq!(q.questions[0].question, "Ship it?");
        assert!(q.questions[0].options[0].recommended());
        assert_eq!(
            p.said.len(),
            1,
            "only what it said since the owner's message"
        );
        assert_eq!(p.last_user_at, Some(1_796_119_200_000));
        assert_eq!(p.images, vec!["/tmp/mock.png", "/Users/me/a b.jpg"]);
        assert_eq!(p.tools.last().unwrap().status, ToolStatus::Running);
    }

    #[test]
    fn peer_row_is_not_owner_activity() {
        let peer = line(json!({
            "type": "user", "isMeta": true, "timestamp": "2026-12-01T11:00:00Z",
            "origin": {"kind": "peer", "from": "uds:/tmp/cc-socks/1.sock", "verifiedPeerPid": 2,
                "msg_id": "m1", "name": "remote-helper", "fromMode": "prompting", "body": "hi"},
            "message": {"content": [{"type": "text", "text": "hi"}]}}));
        let text = [
            human("do it", "2026-12-01T10:00:00Z"),
            says("working"),
            peer,
            says("answering the peer"),
        ]
        .join("\n");
        let p = parse(&text, 12);
        assert_eq!(p.last_user_at, Some(1_796_119_200_000));
        assert_eq!(
            p.said.len(),
            2,
            "a peer message does not reset what was said"
        );
    }

    #[test]
    fn the_assistant_asking_is_not_the_owner_typing() {
        let ask = format!("{LEAD} Your question has not been answered.");
        let mut plain: Value = serde_json::from_str(&human(&ask, "2026-12-01T11:00:00Z")).unwrap();
        plain["message"]["content"] = json!(ask);
        for asked in [human(&ask, "2026-12-01T11:00:00Z"), line(plain)] {
            let text = [
                human("do it", "2026-12-01T10:00:00Z"),
                says("Blue or green?"),
                asked,
                says("Here is a picture. Blue or green?"),
            ]
            .join("\n");
            let p = parse(&text, 12);
            assert_eq!(p.last_user_at, Some(1_796_119_200_000));
            assert_eq!(p.asked_at, Some(1_796_122_800_000));
            assert_eq!(p.said, ["Here is a picture. Blue or green?"]);
        }
    }

    #[test]
    fn an_answered_question_is_not_open_and_sidechains_are_skipped() {
        let side = line(json!({"type": "assistant", "isSidechain": true,
            "message": {"content": [{"type": "text", "text": "subagent chatter"}]}}));
        let text = [ask("q1"), result("q1", false), side].join("\n");
        let p = parse(&text, 12);
        assert!(p.question.is_none());
        assert!(p.said.is_empty());
    }

    /// A dialog that ends as `text`, with the row's own `extra`.
    fn ends(text: &str, failed: bool, answers: Option<Value>) -> String {
        let mut row = json!({"type": "user", "timestamp": "2026-12-01T10:09:00Z",
            "message": {"content": [{"type": "tool_result", "tool_use_id": "q1",
                "is_error": failed, "content": text}]}});
        if let Some(a) = answers {
            row["toolUseResult"] = json!({"questions": [], "answers": a});
        }
        line(row)
    }

    /// The folder is that of what it asks, not where it went since.
    #[test]
    fn a_peek_says_which_folder_its_paths_are_from() {
        let tree = "/Users/me/git/shop/.claude/worktrees/x";
        let row = |cwd: &str, content: Value| {
            let row = json!({"type": "assistant", "cwd": cwd, "message": {"content": content}});
            row.to_string()
        };
        let says = |t: &str| json!([{"type": "text", "text": t}]);
        let ask = json!([{"type": "tool_use", "id": "q1", "name": "AskUserQuestion",
            "input": {"questions": [{"question": "Which one?", "options": []}]}}]);
        let mut rows = vec![row("/Users/me/git/shop", says("Started."))];
        let folder = |rows: &[String]| parse(&rows.join("\n"), 5).folder;
        assert_eq!(folder(&rows).as_deref(), Some("~/git/shop"));
        rows.push(row(
            tree,
            says("Which layout should I use in docs/launch.md?"),
        ));
        rows.push(row("/srv/other/", says("Looked there.")));
        let there = Some("~/git/shop/.claude/worktrees/x");
        assert_eq!(folder(&rows).as_deref(), there);
        rows.push(row("/srv/web/", ask));
        assert_eq!(folder(&rows).as_deref(), Some("/srv/web"));
        // An older question that waits on, once another one was answered in a dialog.
        let at = |minute: u8, row: String| {
            let mut row: Value = serde_json::from_str(&row).unwrap();
            row["timestamp"] = json!(format!("2026-12-01T10:0{minute}:00Z"));
            row.to_string()
        };
        let mut rows = vec![
            row("/srv/a", says("Started.")),
            line(json!({"type": "user", "message": {"content": "Go on."}})),
            at(
                1,
                row("/srv/b", says("Should I delete the old orders table?")),
            ),
            at(2, row("/srv/c", says("Which one?"))),
            row(
                "/srv/c",
                json!([{"type": "tool_use", "id": "q2", "name": "AskUserQuestion",
                "input": {"questions": [{"question": "Which one?", "options": []}]}}]),
            ),
        ];
        rows.push(line(
            json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "tool_use_id": "q2", "content": "The user answered: A"}]}}),
        ));
        assert_eq!(folder(&rows).as_deref(), Some("/srv/b"));
        // An older Claude Code doesn't say.
        let none = json!({"type": "assistant", "message": {"content": says("Hi")}});
        assert_eq!(folder(&[none.to_string()]), None);
    }

    /// An answered dialog is over with the text that asked the same; an older question is not.
    #[test]
    fn a_dialogs_answer_leaves_an_older_question_open() {
        let says = |t: &str, at: &str| {
            let content = json!([{"type": "text", "text": t}]);
            line(json!({"type": "assistant", "timestamp": at, "message": {"content": content}}))
        };
        let table = says(
            "Should I delete the old orders table?",
            "2026-12-01T10:00:00Z",
        );
        let layout = says(
            "Two are drawn. Which layout do you want?",
            "2026-12-01T10:01:00Z",
        );
        let ask = |id: &str, q: &str| {
            tool(
                id,
                "AskUserQuestion",
                json!({"questions": [{"question": q, "options": []}]}),
            )
        };
        let done = |id: &str| {
            let r = json!([{"type": "tool_result", "tool_use_id": id, "content": "The user answered: A"}]);
            line(
                json!({"type": "user", "timestamp": "2026-12-01T10:02:00Z", "message": {"content": r}}),
            )
        };
        let q = "Which layout do you want?";
        let p = |rows: &[String]| parse(&rows.join("\n"), 5);
        let one = p(&[layout.clone(), ask("a", q), done("a")]);
        assert!(one.answered_at.is_some() && one.asks.is_none());
        let mut rows = vec![table, layout, ask("a", q), done("a")];
        let both = p(&rows);
        assert_eq!(both.answered_at, None);
        assert_eq!(both.asked_in_dialog, [1_796_119_260_000]);
        let left = both.asks.unwrap();
        assert_eq!(left.text, "Should I delete the old orders table?");
        // Until a dialog asks that too.
        rows.push(ask("b", "Should I delete the old orders table?"));
        rows.push(done("b"));
        let none = p(&rows);
        assert!(none.answered_at.is_some() && none.asks.is_none());
    }

    /// Claude Code notes what it sends to the model in rows of its own. One of these can come before the row
    /// of the answer, and doesn't say what was answered.
    #[test]
    fn the_copy_of_an_answer_sent_to_the_model_does_not_answer_a_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let raw = json!([{"question": "Which color?", "options": []}]);
        let asked = tool("t1", "AskUserQuestion", json!({"questions": raw}));
        let result =
            json!({"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "Blue"}]});
        let sent = line(json!({"type": "api-request-blob", "message": result}));
        let answer = line(
            json!({"type": "user", "timestamp": "2027-01-01T10:00:00.000Z",
            "message": result, "toolUseResult": {"answers": {"Which color?": "Blue"}}}),
        );
        let read = |rows: &[&String]| {
            let rows: Vec<&str> = rows.iter().map(|r| r.as_str()).collect();
            std::fs::write(&p, rows.join("\n")).unwrap();
            dialogs(&p).unwrap()
        };
        let d = read(&[&asked, &answer, &sent]);
        assert!(d.open.is_empty() && d.done[0].took("Blue"));
        let d = read(&[&asked, &sent, &answer]);
        assert!(d.open.is_empty() && d.done[0].took("Blue"));
        // Only sent so far: what it was answered is still to come.
        let d = read(&[&asked, &sent]);
        assert!(d.open.len() == 1 && d.done.is_empty());
    }

    #[test]
    fn only_an_answer_the_owner_gave_answers_a_dialog() {
        let picked = json!({"Ship it?": "No"});
        for (row, answered) in [
            (
                ends("The user answered: x", false, Some(picked.clone())),
                true,
            ),
            (ends("The user answered: x", false, None), true),
            (
                ends("Your questions have been answered: x", false, None),
                true,
            ),
            // Whatever the words are.
            (ends("Done.", false, Some(picked.clone())), true),
            (
                ends(
                    "The user did not answer the questions.",
                    false,
                    Some(json!({})),
                ),
                false,
            ),
            (
                ends("The user did not answer the questions.", false, None),
                false,
            ),
            (
                ends("The user answered: x", false, Some(json!({"Ship it?": ""}))),
                false,
            ),
            (
                ends(
                    "The user doesn't want to proceed with this tool use.",
                    true,
                    None,
                ),
                false,
            ),
            (ends("The user answered: x", true, Some(picked)), false),
            (ends("", false, None), false),
        ] {
            let text = [
                human("go", "2026-12-01T10:00:00Z"),
                says("Ship it?"),
                ask("q1"),
                row.clone(),
            ];
            let p = parse(&text.join("\n"), 12);
            assert!(p.question.is_none());
            assert_eq!(p.answered_at.is_some(), answered, "{row}");
            // It is not the owner writing there, and nothing said is lost.
            assert_eq!(p.last_user_at, Some(1_796_119_200_000));
            assert_eq!(p.said, ["Ship it?"]);
        }
    }

    #[test]
    fn tools_pair_results_keep_the_last_n_and_never_carry_output() {
        let mut lines = vec![];
        for i in 0..5 {
            lines.push(tool(
                &format!("t{i}"),
                "Bash",
                json!({"command": format!("cd /x && make {i}")}),
            ));
        }
        lines.push(result("t3", true));
        lines.push(result("t4", false));
        let p = parse(&lines.join("\n"), 2);
        assert_eq!(p.tools.len(), 2);
        assert_eq!(p.tools[0].summary, "make 3");
        assert_eq!(p.tools[0].status, ToolStatus::Error);
        assert_eq!(p.tools[1].status, ToolStatus::Ok);
        assert!(!serde_json::to_string(&p).unwrap().contains("SECRET OUTPUT"));
    }

    #[test]
    fn redaction_masks_credentials_in_text_and_summaries() {
        let text = [
            says("token is xoxb-FAKE-0000-abcdef and Bearer abcdefgh"),
            tool(
                "t",
                "Bash",
                json!({"description": "call api with token=FAKEFAKEFAKE"}),
            ),
        ]
        .join("\n");
        let p = parse(&text, 12);
        let s = serde_json::to_string(&p).unwrap();
        assert!(!s.contains("FAKE-0000"), "{s}");
        assert!(!s.contains("abcdefgh"));
        assert!(!s.contains("FAKEFAKEFAKE"));
        assert!(s.contains("xoxb-•••"));
        assert_eq!(redact("sk-ab"), "sk-ab", "too short to be a key");
    }

    #[test]
    fn garbage_lines_are_ignored() {
        let p = parse("not json\n{\"type\":7}\n", 12);
        assert_eq!(p, Peek::default());
    }

    #[test]
    fn attached_matches_a_job_only_in_its_own_profile() {
        let (a, b) = (Path::new("/h/.claude-a"), Path::new("/h/.claude-b"));
        let default = Path::new("/h/.claude");
        // `ps axeww` lines: the command, then its environment.
        let ps = "node /opt/bin/claude attach ab12 PATH=/bin CLAUDE_CONFIG_DIR=/h/.claude-a/\n\
                  node /opt/bin/claude attach cd34 PATH=/bin\n\
                  node /opt/bin/claude attach 5e55-full-session-id HOME=/h CLAUDE_CONFIG_DIR=/h/.claude-b\n";
        assert!(attached_in(ps, a, default, "ab12", "s-1"));
        assert!(
            !attached_in(ps, b, default, "ab12", "s-1"),
            "same job id, other profile"
        );
        // No CLAUDE_CONFIG_DIR: the default profile.
        assert!(attached_in(ps, default, default, "cd34", "s-2"));
        assert!(!attached_in(ps, a, default, "cd34", "s-2"));
        // A session id is unique: it matches whatever the dir.
        assert!(attached_in(ps, a, default, "zz99", "5e55-full-session-id"));
        assert!(!attached_in(ps, a, default, "zz99", "s-3"));
    }

    #[test]
    fn attach_targets_from_ps() {
        let ps = "/usr/bin/zsh\nnode /opt/bin/claude attach ab12\nclaude attach 'cd34'\n\
                  /Users/me/bin/claude-wrapper --x attach ef56\nvim attach notes\nclaude attach\n";
        assert_eq!(attach_targets(ps), vec!["ab12", "cd34", "ef56"]);
    }

    #[test]
    fn a_job_file_being_rewritten_names_no_transcript() {
        // A live tail asks where the transcript is now; a job file it can't read (half written)
        // must not send it back to the session's first transcript.
        let d = tempfile::tempdir().unwrap();
        let first = "ae219ff6-0000-0000-0000-000000000001";
        let now = "d3853600-0000-0000-0000-000000000002";
        let project = d.path().join("projects/-r");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(format!("{first}.jsonl")), "{}\n").unwrap();
        let current = project.join(format!("{now}.jsonl"));
        std::fs::write(&current, "{}\n").unwrap();
        let job = d.path().join("jobs/ae219ff6");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId": first, "resumeSessionId": now}).to_string(),
        )
        .unwrap();
        assert_eq!(
            named_transcript(d.path(), "ae219ff6", first),
            Some(current.clone())
        );
        std::fs::write(job.join("state.json"), r#"{"sessionId": "ae2"#).unwrap();
        assert_eq!(named_transcript(d.path(), "ae219ff6", first), None);
        std::fs::remove_file(job.join("state.json")).unwrap();
        assert_eq!(named_transcript(d.path(), "ae219ff6", first), None);
    }

    #[test]
    fn finds_the_job_and_transcript_from_job_files() {
        let d = tempfile::tempdir().unwrap();
        let transcript = d.path().join("t.jsonl");
        std::fs::write(&transcript, says("hello")).unwrap();
        let job = d.path().join("jobs/ab12");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId": "s-1", "linkScanPath": transcript, "suggestedReply": "yes"})
                .to_string(),
        )
        .unwrap();
        assert_eq!(job_for_session(d.path(), "s-1").as_deref(), Some("ab12"));
        assert_eq!(job_for_session(d.path(), "s-2"), None);
        let state = read_state(d.path(), "ab12");
        assert_eq!(
            transcript_path(d.path(), "s-1", state.as_ref()),
            Some(transcript)
        );
        // Without a job file, the projects folder.
        let proj = d.path().join("projects/p");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(proj.join("s-9.jsonl"), "").unwrap();
        assert_eq!(
            transcript_path(d.path(), "s-9", None),
            Some(proj.join("s-9.jsonl"))
        );
        assert_eq!(transcript_path(d.path(), "../etc", None), None);
    }

    #[tokio::test]
    async fn peek_reads_this_machines_session() {
        let d = tempfile::tempdir().unwrap();
        let transcript = d.path().join("t.jsonl");
        std::fs::write(&transcript, [says("hi"), ask("q")].join("\n")).unwrap();
        let job = d.path().join("jobs/ab12");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId": "s-1", "linkScanPath": transcript, "suggestedReply": "Yes"})
                .to_string(),
        )
        .unwrap();
        let mut cli = ClaudeCli::new(vec!["false".into()]);
        cli.config_dir = Some(d.path().to_path_buf());
        let p = cli.peek("s-1", 12).await.unwrap();
        assert!(p.transcript);
        assert_eq!(p.session_id, "s-1");
        assert_eq!(p.suggested_reply.as_deref(), Some("Yes"));
        assert!(p.question.is_some());
        assert!(!p.attached);
    }

    /// What the phone shows of a question in a session's text comes read from here, so it reads it as the
    /// view does.
    #[tokio::test]
    async fn a_peek_says_what_the_last_message_asks() {
        let d = tempfile::tempdir().unwrap();
        let transcript = d.path().join("t.jsonl");
        let text = "Both are drawn.\n\nWhich do you want?\n\n- red\n- blue";
        std::fs::write(
            &transcript,
            json!({"type": "assistant", "uuid": "00000000-0000-4000-8000-000000000001",
                "parentUuid": null, "message": {"content": [{"type": "text", "text": text}]}})
            .to_string(),
        )
        .unwrap();
        let job = d.path().join("jobs/ab12");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId": "s-1", "linkScanPath": transcript}).to_string(),
        )
        .unwrap();
        let mut cli = ClaudeCli::new(vec!["false".into()]);
        cli.config_dir = Some(d.path().to_path_buf());
        let p = cli.peek_with("s-1", 1, true).await.unwrap();
        let w = p.wrote.expect("the message asks");
        assert_eq!(w.line.as_deref(), Some("Which do you want?"));
        assert_eq!(w.choices, ["red", "blue"]);
        assert_eq!(w.rest, "Both are drawn.");
        // Only who asks for what is shown gets it.
        assert_eq!(cli.peek("s-1", 1).await.unwrap().wrote, None);
    }

    /// What the owner said last, typed or in a dialog; what pooltime wrote is none of it, and its
    /// own asking through a dialog answers nothing.
    #[test]
    fn the_owners_last_words_are_theirs() {
        let ask = json!({"type": "assistant", "timestamp": "2026-12-01T10:01:00Z", "message": {
            "content": [{"type": "tool_use", "id": "q1", "name": "AskUserQuestion", "input": {
                "questions": [{"question": "Ship it?", "options": [{"label": "Yes"}]}]}}]}})
        .to_string();
        let ends = |said: &str| {
            json!({"type": "user", "timestamp": "2026-12-01T10:02:00Z",
                "toolUseResult": {"answers": {"Ship it?": said}},
                "message": {"content": [{"type": "tool_result", "tool_use_id": "q1",
                    "content": "The user answered: x"}]}})
            .to_string()
        };
        let typed = |t: &str| human(t, "2026-12-01T10:00:00Z");
        let of = |rows: &[String]| parse(&rows.join("\n"), 12);
        let p = of(&[typed("go")]);
        assert_eq!(p.owner_said.unwrap().text, "go");
        let p = of(&[typed("go"), ask.clone(), ends("Yes, token=FAKE123")]);
        let said = p.owner_said.unwrap();
        assert_eq!(said.text, "Yes, token=•••");
        assert_eq!(Some(said.at), p.answered_at);
        let asks = format!("{LEAD} Your question has not been answered.");
        let p = of(&[typed("go"), ask, ends(&asks)]);
        assert_eq!(p.owner_said.unwrap().text, "go");
        // The pictures of an answer from here are no words of it, and a path they typed is.
        for (path, words) in [
            ("/tmp/pooltime-images/ab-1.jpg", "Like this."),
            ("/tmp/ab-1.jpg", "Like this. [Image: source: /tmp/ab-1.jpg]"),
        ] {
            let said = of(&[typed(&format!("Like this. [Image: source: {path}]"))]);
            assert_eq!(said.owner_said.unwrap().text, words);
        }
        assert_eq!((p.answered_at, p.question), (None, None));
        assert!(p.asked_at.is_some());
        let p = of(&[
            typed("go"),
            typed("[pooltime] This session moved from a to b."),
        ]);
        assert_eq!(p.owner_said.unwrap().text, "go");
    }
}
