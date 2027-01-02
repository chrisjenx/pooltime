//! Transcript pages for fleet views: Claude Code's JSONL turned into
//! [`crate::fleet::transcript`] entries (user and assistant messages; text, thinking, tool calls
//! and results), redacted like [`super::peek`] and capped. Only the live conversation is sent:
//! the dead branches a rewind leaves in the file are skipped ([`super::chain`]). Read
//! defensively: a line this code does not understand is skipped, never an error.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::peek::{job_for_session, read_state, redact_prefix, transcript_path};
use super::ClaudeCli;
use crate::fleet::transcript::{
    Block, Compaction, TranscriptEntry, TranscriptPage, DEFAULT_PAGE, MAX_PAGE,
};

/// Longest text, thinking or tool result string sent (bytes).
const MAX_TEXT: usize = 16 * 1024;
/// Longest string inside a tool call's input.
const MAX_INPUT_STRING: usize = 8 * 1024;
/// A page stops growing past this many bytes of entries.
const MAX_PAGE_BYTES: usize = 256 * 1024;
/// Paging back reads windows from this size, doubling up to [`MAX_SCAN`].
const FIRST_WINDOW: u64 = 1 << 20;
const MAX_SCAN: u64 = 16 << 20;

impl ClaudeCli {
    /// The JSONL file of `session_id` on this machine, or of its subagent `agent_id`.
    pub async fn transcript_file(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
    ) -> Result<PathBuf> {
        if let Some(a) = agent_id {
            if a.is_empty()
                || !a
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                bail!("not a subagent id");
            }
        }
        let job = self.session_job(session_id).await?;
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let main = tokio::task::spawn_blocking(move || job_transcript(&dir, job.as_deref(), &sid))
            .await?
            .context("no transcript for that session on this machine")?;
        Ok(match agent_id {
            None => main,
            Some(a) => subagent_dir(&main).join(format!("agent-{a}.jsonl")),
        })
    }

    /// The job of `session_id` (either id of a resumed session) on this machine: from the job
    /// files, else per `claude agents`; `None` when neither knows it.
    pub(crate) async fn session_job(&self, session_id: &str) -> Result<Option<String>> {
        let dir = self.resolved_config_dir();
        let sid = session_id.to_owned();
        let found = tokio::task::spawn_blocking(move || job_for_session(&dir, &sid)).await?;
        Ok(match found {
            Some(j) => Some(j),
            None => self.job_id_for_session(session_id).await.ok(),
        })
    }
}

/// The transcript `job` (of `session_id`) runs now: its job file names it, and a resume or
/// compaction moves it to a new file while the session's id stays.
pub fn job_transcript(config_dir: &Path, job: Option<&str>, session_id: &str) -> Option<PathBuf> {
    let state = job.and_then(|j| read_state(config_dir, j));
    transcript_path(config_dir, session_id, state.as_ref())
}

/// Where Claude Code keeps the subagent transcripts of the session whose file is `main`.
pub fn subagent_dir(main: &Path) -> PathBuf {
    main.with_extension("").join("subagents")
}

/// The subagent id of a `subagents/agent-<id>.jsonl` file.
pub fn subagent_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let id = name.strip_prefix("agent-")?.strip_suffix(".jsonl")?;
    (!id.is_empty()).then(|| id.to_owned())
}

fn page_limit(limit: Option<u32>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE) as usize
}

/// Which rows a page keeps: the live conversation of a session's own file (subagent files have
/// no rewinds and are taken whole).
enum Keep {
    All,
    Live(super::chain::Locked),
}

impl Keep {
    fn of(path: &Path, agent_id: Option<&str>) -> Keep {
        if agent_id.is_some() {
            return Keep::All;
        }
        match super::chain::open(path) {
            Ok(ix) => Keep::Live(ix),
            // Unreadable here means unreadable for the page too, which says so.
            Err(_) => Keep::All,
        }
    }

    fn entry(&self, line: &[u8], offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
        let e = entry_at(line, offset, agent_id)?;
        match self {
            Keep::All => Some(e),
            Keep::Live(ix) => ix.get().shows(&e.uuid).then_some(e),
        }
    }

    fn rewound_after(&self, after: u64) -> bool {
        match self {
            Keep::All => false,
            Keep::Live(ix) => ix.get().rewound_after(after),
        }
    }
}

/// Whether a reader that has everything up to byte `after` must start over: the file was
/// rewritten (it is shorter), or the conversation was rewound past what it has.
pub fn must_reset(path: &Path, after: u64) -> bool {
    let len = std::fs::metadata(path).map_or(0, |m| m.len());
    after > len || Keep::of(path, None).rewound_after(after)
}

/// Entries from byte `after` on (complete lines only), up to `limit`. When the conversation was
/// rewound past `after` (what the reader has includes a dead branch), the newest page instead,
/// with `reset` set.
pub fn page_after(
    path: &Path,
    after: u64,
    limit: Option<u32>,
    agent_id: Option<&str>,
) -> Result<TranscriptPage> {
    let keep = Keep::of(path, agent_id);
    if keep.rewound_after(after) {
        let mut page = page_before_with(&keep, path, None, limit, agent_id)?;
        page.reset = true;
        return Ok(page);
    }
    page_from(&keep, path, after, limit, agent_id)
}

/// Entries from the first one written at `at` (Unix ms) or later, as [`page_after`] of where it
/// stands; empty when nothing is that new.
pub fn page_at(
    path: &Path,
    at: u64,
    limit: Option<u32>,
    agent_id: Option<&str>,
) -> Result<TranscriptPage> {
    let keep = Keep::of(path, agent_id);
    let mut reader = BufReader::new(std::fs::File::open(path).context("open the transcript")?);
    let (mut pos, mut line) = (0, Vec::new());
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 || line.last() != Some(&b'\n') {
            break;
        }
        if written_at(&line).is_some_and(|t| t >= at) && keep.entry(&line, pos, agent_id).is_some()
        {
            break;
        }
        pos += n as u64;
    }
    let mut page = page_from(&keep, path, pos, limit, agent_id)?;
    page.before = Some(pos).filter(|p| *p > 0);
    Ok(page)
}

/// When the row `line` was written, without reading all of it: a quoted `timestamp` in a message
/// has its quotes escaped, one inside a tool's result does no harm (the row is read after).
pub(super) fn written_at(line: &[u8]) -> Option<u64> {
    const KEY: &[u8] = b"\"timestamp\":\"";
    let mut times = memchr::memmem::find_iter(line, KEY).filter_map(|i| {
        let rest = &line[i + KEY.len()..];
        let end = rest.iter().take(40).position(|b| *b == b'"')?;
        super::state::parse_iso_ms(std::str::from_utf8(&rest[..end]).ok()?)
    });
    let last = times.next()?;
    Some(times.fold(last, u64::max))
}

fn page_from(
    keep: &Keep,
    path: &Path,
    after: u64,
    limit: Option<u32>,
    agent_id: Option<&str>,
) -> Result<TranscriptPage> {
    let limit = page_limit(limit);
    let mut f = std::fs::File::open(path).context("open the transcript")?;
    let len = f.metadata()?.len();
    let reset = after > len;
    let mut pos = if reset { 0 } else { after };
    f.seek(SeekFrom::Start(pos))?;
    let mut reader = BufReader::new(f);
    let mut entries = Vec::new();
    let mut bytes = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 || line.last() != Some(&b'\n') {
            break; // the end, or a line still being written
        }
        if let Some(e) = keep.entry(&line, pos, agent_id) {
            bytes += size_of(&e);
            entries.push(e);
        }
        pos += n as u64;
        if entries.len() >= limit || bytes >= MAX_PAGE_BYTES {
            break;
        }
    }
    Ok(TranscriptPage {
        entries,
        before: None,
        after: pos,
        more: pos < len && has_complete_line(path, pos),
        reset,
        agent_id: agent_id.map(str::to_owned),
    })
}

fn has_complete_line(path: &Path, from: u64) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    if f.seek(SeekFrom::Start(from)).is_err() {
        return false;
    }
    let mut buf = [0u8; 64 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) | Err(_) => return false,
            Ok(n) if buf[..n].contains(&b'\n') => return true,
            Ok(_) => {}
        }
    }
}

/// The newest `limit` entries that end at or before byte `before` (default: the end).
pub fn page_before(
    path: &Path,
    before: Option<u64>,
    limit: Option<u32>,
    agent_id: Option<&str>,
) -> Result<TranscriptPage> {
    page_before_with(&Keep::of(path, agent_id), path, before, limit, agent_id)
}

fn page_before_with(
    rows: &Keep,
    path: &Path,
    before: Option<u64>,
    limit: Option<u32>,
    agent_id: Option<&str>,
) -> Result<TranscriptPage> {
    page_before_in(rows, path, before, limit, agent_id, FIRST_WINDOW, MAX_SCAN)
}

/// [`page_before`] of the rows `rows` keeps, reading back windows from `first_window` bytes,
/// doubling up to `max_scan`. Each window reads and parses only the bytes before the previous
/// one: whole lines from them, plus the line the previous window started inside, now that it is
/// whole.
fn page_before_in(
    rows: &Keep,
    path: &Path,
    before: Option<u64>,
    limit: Option<u32>,
    agent_id: Option<&str>,
    first_window: u64,
    max_scan: u64,
) -> Result<TranscriptPage> {
    let limit = page_limit(limit);
    let mut f = std::fs::File::open(path).context("open the transcript")?;
    let len = f.metadata()?.len();
    let end = before.map_or(len, |b| b.min(len));
    // Entries of the whole lines read so far, oldest first.
    let mut all: Vec<TranscriptEntry> = Vec::new();
    // The bytes from the window's start up to its first whole line (part of a line that may
    // start earlier), read but not parsed yet.
    let mut head: Vec<u8> = Vec::new();
    // Bytes before this are not read yet.
    let mut read_from = end;
    // Just past the last line end before `end`, once one is seen.
    let mut last_end: Option<u64> = None;
    let mut window = first_window;
    loop {
        let start = end.saturating_sub(window);
        // `buf` is the bytes from `start` up to the first whole line already parsed (or `end`).
        let mut buf = vec![0u8; (read_from - start) as usize];
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut buf)?;
        buf.append(&mut head);
        read_from = start;
        // Whole lines only: skip a partial first line (unless at the start) and a partial last
        // one (only possible while no line end has been seen).
        let first = if start == 0 {
            0
        } else {
            match buf.iter().position(|&b| b == b'\n') {
                Some(i) => i + 1,
                None => buf.len(),
            }
        };
        let stop = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        if last_end.is_none() && stop > 0 {
            last_end = Some(start + stop as u64);
        }
        let mut older = Vec::new();
        let mut pos = first;
        while pos < stop {
            let nl = pos
                + buf[pos..stop]
                    .iter()
                    .position(|&b| b == b'\n')
                    .unwrap_or(stop - pos);
            if let Some(e) = rows.entry(&buf[pos..nl], start + pos as u64, agent_id) {
                older.push(e);
            }
            pos = nl + 1;
        }
        older.append(&mut all);
        all = older;
        buf.truncate(first);
        head = buf;
        let first = start + first as u64;
        // A row larger than the scan is read to its start: without any of it, the page would be where
        // it was asked for, which reads as the start of the conversation.
        let enough = all.len() >= limit || start == 0 || (window >= max_scan && first < end);
        if !enough {
            window *= 2;
            continue;
        }
        let total = all.len();
        let mut bytes = 0;
        let mut keep = 0;
        for e in all.iter().rev() {
            bytes += size_of(e);
            if keep > 0 && (keep >= limit || bytes > MAX_PAGE_BYTES) {
                break;
            }
            keep += 1;
        }
        let entries: Vec<TranscriptEntry> = all.into_iter().skip(total - keep).collect();
        let at_start = start == 0 && keep == total;
        let before = if at_start {
            None
        } else {
            Some(entries.first().map_or(first, |e| e.offset))
        };
        return Ok(TranscriptPage {
            entries,
            before,
            after: last_end.unwrap_or(first),
            more: false,
            reset: false,
            agent_id: agent_id.map(str::to_owned),
        });
    }
}

pub(crate) fn size_of(e: &TranscriptEntry) -> usize {
    serde_json::to_vec(e).map_or(0, |v| v.len())
}

/// Cut `s` to `max` bytes at a character boundary.
fn cap(s: &str, max: usize, truncated: &mut bool) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    *truncated = true;
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// `s` redacted and capped at `max` bytes. Only as much of `s` is redacted as the cap keeps.
fn clean_text(s: &str, max: usize) -> (String, bool) {
    let mut t = false;
    (cap(&redact_prefix(s, max), max, &mut t), t)
}

/// A tool call's input with every string redacted and capped.
fn clean_input(v: &Value, truncated: &mut bool) -> Value {
    match v {
        Value::String(s) => Value::String(cap(
            &redact_prefix(s, MAX_INPUT_STRING),
            MAX_INPUT_STRING,
            truncated,
        )),
        Value::Array(a) => Value::Array(a.iter().map(|x| clean_input(x, truncated)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), clean_input(x, truncated)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The text of a tool result's `content` (a string or text/image blocks) and its image count.
fn result_text(content: Option<&Value>) -> (String, u32) {
    match content {
        Some(Value::String(s)) => (s.clone(), 0),
        Some(Value::Array(parts)) => {
            let mut text = Vec::new();
            let mut images = 0;
            for p in parts {
                match p.get("type").and_then(Value::as_str) {
                    Some("text") => text.push(p.get("text").and_then(Value::as_str).unwrap_or("")),
                    Some("image") => images += 1,
                    _ => {}
                }
            }
            (text.join("\n"), images)
        }
        _ => (String::new(), 0),
    }
}

/// [`entry`] of a raw line, skipping lines that certainly aren't messages without parsing them.
fn entry_at(line: &[u8], offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
    if !may_be_message(line) && !may_be_queued_or_compact(line) {
        return None;
    }
    entry(&String::from_utf8_lossy(line), offset, agent_id)
}

/// Whether `line` may be a queued message or a compaction ([`entry`] keeps those too): it names
/// the attachment or system row type.
fn may_be_queued_or_compact(line: &[u8]) -> bool {
    let has = |n: &[u8]| line.windows(n.len()).any(|w| w == n);
    has(b"\"queued_command\"") || has(b"\"compact_boundary\"")
}

/// Whether `line` may be a user or assistant row, read cheaply: `false` only when it is certainly
/// not one ([`entry`] would skip it), because it is a JSON object none of whose top-level
/// `"type"` keys is `"user"` or `"assistant"` (Claude Code's progress, system, summary, snapshot
/// and request lines). Anything this doesn't read plainly (not an object, escapes in a key or in
/// the type) is a maybe, left to [`entry`].
fn may_be_message(line: &[u8]) -> bool {
    let ws = |mut i: usize| {
        while matches!(line.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            i += 1;
        }
        i
    };
    let mut i = ws(0);
    if line.get(i) != Some(&b'{') {
        return true;
    }
    i = ws(i + 1);
    if line.get(i) == Some(&b'}') {
        return false;
    }
    loop {
        let Some((key, next)) = plain_string(line, i) else {
            return true;
        };
        i = ws(next);
        if line.get(i) != Some(&b':') {
            return true;
        }
        i = ws(i + 1);
        if key == b"type" && line.get(i) == Some(&b'"') {
            match plain_string(line, i) {
                Some((b"user" | b"assistant", _)) | None => return true,
                Some((_, next)) => i = next,
            }
        } else {
            match skip_value(line, i) {
                Some(next) => i = next,
                None => return true,
            }
        }
        i = ws(i);
        match line.get(i) {
            Some(b',') => i = ws(i + 1),
            Some(b'}') => return false,
            _ => return true,
        }
    }
}

/// The string starting at `line[i]` (a `"`) when it has no escapes, and the index after it.
fn plain_string(line: &[u8], i: usize) -> Option<(&[u8], usize)> {
    if line.get(i) != Some(&b'"') {
        return None;
    }
    let len = line[i + 1..]
        .iter()
        .position(|&b| b == b'"' || b == b'\\')?;
    (line[i + 1 + len] == b'"').then(|| (&line[i + 1..i + 1 + len], i + len + 2))
}

/// The index just after the JSON value starting at `line[i]`, read loosely (strings with their
/// escapes, nested objects and arrays by depth); `None` when it runs off the end.
fn skip_value(line: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0usize;
    loop {
        match *line.get(i)? {
            b'"' => {
                i += 1;
                loop {
                    i += line
                        .get(i..)?
                        .iter()
                        .position(|&b| b == b'"' || b == b'\\')?;
                    if line[i] == b'"' {
                        break;
                    }
                    i += 2;
                }
                i += 1;
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' if depth > 0 => {
                depth -= 1;
                i += 1;
            }
            b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r' if depth == 0 => return Some(i),
            _ => i += 1,
        }
        if depth == 0 && i > 0 && matches!(line[i - 1], b'"' | b'}' | b']') {
            return Some(i);
        }
    }
}

/// One JSONL line as an entry, when it is a user or assistant message with something to show, a
/// message the user sent while Claude was working (delivered mid-turn), or a compaction.
pub fn entry(line: &str, offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
    let row: Value = serde_json::from_str(line.trim_end()).ok()?;
    let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    if agent_id.is_none() && flag("isSidechain") {
        return None;
    }
    match row.get("type").and_then(Value::as_str)? {
        "user" | "assistant" => message_entry(&row, offset, agent_id),
        "attachment" => queued_entry(&row, offset, agent_id),
        "system" => compact_entry(&row, offset, agent_id),
        _ => None,
    }
}

/// An entry of `row` with everything but its role and blocks taken from the row.
fn base_entry(row: &Value, offset: u64, agent_id: Option<&str>, role: &str) -> TranscriptEntry {
    let str_of = |k: &str| row.get(k).and_then(Value::as_str).map(str::to_owned);
    TranscriptEntry {
        offset,
        uuid: str_of("uuid").unwrap_or_default(),
        at: str_of("timestamp"),
        role: role.to_owned(),
        agent_id: agent_id.map(str::to_owned).or_else(|| str_of("agentId")),
        ..TranscriptEntry::default()
    }
}

/// `origin.kind` of `v` (or a plain-string `origin`).
fn origin_of(v: &Value) -> Option<String> {
    v.pointer("/origin/kind")
        .or_else(|| v.get("origin"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn message_entry(row: &Value, offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
    let role = row.get("type").and_then(Value::as_str)?;
    let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    let content = row.pointer("/message/content")?;
    let origin = origin_of(row);
    // Meta rows are Claude Code's own, not the user's: all are skipped but a task notification
    // (subagent transcripts mark every one meta), which says a background task has finished.
    let meta = flag("isMeta");
    if meta && !is_task_notification(origin.as_deref(), content) {
        return None;
    }
    // A reply sent with images from the phone or a view, as Claude Code writes it once it takes
    // it (when idle, or as the turn ends): its text with the agent's `[Image: source: <path>]`
    // tags. Shown as the images they are, as a queued one is (`queued_entry`).
    let person = role == "user" && origin.as_deref().is_none_or(|o| o == "human");
    let reply = match content {
        Value::String(s) if person => split_reply_images(s),
        _ => None,
    };
    let blocks = match reply {
        Some((text, images)) => {
            let mut blocks = Vec::new();
            if !text.is_empty() {
                let (text, truncated) = clean_text(&text, MAX_TEXT);
                blocks.push(Block::Text { text, truncated });
            }
            blocks.extend(images);
            blocks
        }
        None => blocks_of(row, content),
    };
    if blocks.is_empty() {
        return None;
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str).map(str::to_owned);
    Some(TranscriptEntry {
        blocks,
        origin,
        prompt_source: str_of("promptSource"),
        meta,
        compact_summary: role == "user" && flag("isCompactSummary"),
        ..base_entry(row, offset, agent_id, role)
    })
}

/// A message the user sent while Claude was working, as Claude Code records it when it hands the
/// message to Claude mid-turn: an `attachment` row of type `queued_command` (mode `prompt`, from
/// a human), whose `prompt` is the text or content blocks. Queued task notifications and other
/// agents' messages are Claude Code's own and are skipped. A message still waiting in the queue
/// has no row yet (only a `queue-operation` line), and one taken when the turn ended is an
/// ordinary user row.
fn queued_entry(row: &Value, offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
    let att = row.get("attachment")?;
    if att.get("type").and_then(Value::as_str) != Some("queued_command") {
        return None;
    }
    let meta = |v: &Value| v.get("isMeta").and_then(Value::as_bool) == Some(true);
    if meta(row) || meta(att) {
        return None;
    }
    let mode = att.get("commandMode").and_then(Value::as_str);
    let origin = origin_of(att);
    let typed = match (mode, origin.as_deref()) {
        (Some(m), o) => m == "prompt" && o.is_none_or(|o| o == "human"),
        (None, o) => o == Some("human"),
    };
    if !typed {
        return None;
    }
    let blocks = match att.get("prompt")? {
        Value::String(s) if !s.trim().is_empty() => {
            // A pasted image waits in the queue as its `[Image: source: <path>]` text: shown as
            // the image it is, not the path.
            let (s, images) = split_image_sources(s);
            let mut blocks = Vec::new();
            if !s.trim().is_empty() {
                let (text, truncated) = clean_text(&s, MAX_TEXT);
                blocks.push(Block::Text { text, truncated });
            }
            blocks.extend(images);
            blocks
        }
        parts @ Value::Array(_) => blocks_of(row, parts),
        _ => Vec::new(),
    };
    if blocks.is_empty() {
        return None;
    }
    Some(TranscriptEntry {
        blocks,
        origin: Some(origin.unwrap_or_else(|| "human".to_owned())),
        queued: true,
        ..base_entry(row, offset, agent_id, "user")
    })
}

const IMAGE_SOURCE: &str = "[Image: source: ";

/// `text` without its `[Image: source: <path>]` tags (Claude Code's text for a pasted image, and
/// what the agent appends for one sent from the phone), and an image block for each.
fn split_image_sources(text: &str) -> (String, Vec<Block>) {
    let mut rest = text;
    let mut out = String::new();
    let mut images = Vec::new();
    while let Some(start) = rest.find(IMAGE_SOURCE) {
        let after = &rest[start + IMAGE_SOURCE.len()..];
        let Some(end) = after.find(']') else { break };
        out.push_str(rest[..start].trim_end_matches([' ', '\t']));
        images.push(image_block(&after[..end]));
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    (out, images)
}

/// An image block for the image file at `path`, its type from the extension (empty if unknown).
fn image_block(path: &str) -> Block {
    let media_type = match image_ext(path).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "",
    };
    Block::Image {
        media_type: media_type.to_owned(),
    }
}

fn image_ext(path: &str) -> Option<String> {
    path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())
}

/// Whether `path` is an image the agent saved for a reply (`fleet::agent::images`):
/// `<hex>-<n>.<png|jpg|jpeg|gif|webp>` in a `pooltime-images` folder.
fn agent_image(path: &str) -> bool {
    let p = Path::new(path);
    let in_folder = p
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|d| d == "pooltime-images");
    let Some((stem, _)) = p
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.rsplit_once('.'))
    else {
        return false;
    };
    let named = stem.split_once('-').is_some_and(|(hex, n)| {
        !hex.is_empty()
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
    });
    let image = matches!(
        image_ext(path).as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp")
    );
    in_folder && named && image
}

/// `text` without the `[Image: source: <path>]` tags the agent appended to a reply sent with
/// images (only a run of them at the end, each pointing at an image it saved), and an image
/// block for each; `None` when it ends with none. Anything a person typed stays as typed.
pub(super) fn split_reply_images(text: &str) -> Option<(String, Vec<Block>)> {
    let mut rest = text.trim_end();
    let mut images = Vec::new();
    while let Some(inner) = rest.strip_suffix(']') {
        let Some(start) = inner.rfind(IMAGE_SOURCE) else {
            break;
        };
        let path = &inner[start + IMAGE_SOURCE.len()..];
        if path.contains(']') || !agent_image(path) {
            break;
        }
        images.push(image_block(path));
        rest = inner[..start].trim_end();
    }
    if images.is_empty() {
        return None;
    }
    images.reverse();
    Some((rest.to_owned(), images))
}

/// Whether a transcript's `line` is a compaction of the session's own conversation.
pub fn is_compaction(line: &[u8]) -> bool {
    memchr::memmem::find(line, b"\"compact_boundary\"").is_some()
        && serde_json::from_slice::<Value>(line).is_ok_and(|row| {
            row["type"] == "system"
                && row["subtype"] == "compact_boundary"
                && row["isSidechain"] != true
        })
}

/// A compaction: Claude Code's `system` row of subtype `compact_boundary`, with what its
/// `compactMetadata` says (trigger, tokens before and after).
fn compact_entry(row: &Value, offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
    if row.get("subtype").and_then(Value::as_str) != Some("compact_boundary") {
        return None;
    }
    let meta = row.get("compactMetadata");
    let field = |k: &str| meta.and_then(|m| m.get(k));
    Some(TranscriptEntry {
        compact: Some(Compaction {
            trigger: field("trigger").and_then(Value::as_str).map(str::to_owned),
            pre_tokens: field("preTokens").and_then(Value::as_u64),
            post_tokens: field("postTokens").and_then(Value::as_u64),
        }),
        ..base_entry(row, offset, agent_id, "system")
    })
}

/// The blocks of a message's `content` (a string or content blocks) in row `row`.
fn blocks_of(row: &Value, content: &Value) -> Vec<Block> {
    let mut blocks = Vec::new();
    match content {
        Value::String(s) if !s.trim().is_empty() => {
            let (text, truncated) = clean_text(s, MAX_TEXT);
            blocks.push(Block::Text { text, truncated });
        }
        Value::Array(parts) => {
            for c in parts {
                let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
                match c.get("type").and_then(Value::as_str) {
                    Some("text") if !s("text").trim().is_empty() => {
                        let (text, truncated) = clean_text(s("text"), MAX_TEXT);
                        blocks.push(Block::Text { text, truncated });
                    }
                    Some("thinking") if !s("thinking").trim().is_empty() => {
                        let (text, truncated) = clean_text(s("thinking"), MAX_TEXT);
                        blocks.push(Block::Thinking { text, truncated });
                    }
                    Some("tool_use") => {
                        let mut truncated = false;
                        let input =
                            clean_input(c.get("input").unwrap_or(&Value::Null), &mut truncated);
                        blocks.push(Block::ToolUse {
                            id: s("id").to_owned(),
                            name: s("name").to_owned(),
                            input,
                            truncated,
                        });
                    }
                    Some("tool_result") => {
                        let (raw, images) = result_text(c.get("content"));
                        let (text, truncated) = clean_text(&raw, MAX_TEXT);
                        blocks.push(Block::ToolResult {
                            tool_use_id: s("tool_use_id").to_owned(),
                            text,
                            is_error: c.get("is_error").and_then(Value::as_bool) == Some(true),
                            images,
                            agent_id: row
                                .pointer("/toolUseResult/agentId")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            truncated,
                        });
                    }
                    Some("image") => blocks.push(Block::Image {
                        media_type: c
                            .pointer("/source/media_type")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    }),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    blocks
}

/// Whether a row is a `<task-notification>`: its origin says so, or its text (a string or the
/// first text block) starts with the tag.
pub(crate) fn is_task_notification(origin: Option<&str>, content: &Value) -> bool {
    let text = match content {
        Value::String(s) => Some(s.as_str()),
        Value::Array(parts) => parts
            .iter()
            .find(|c| c.get("type").and_then(Value::as_str) == Some("text"))
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str),
        _ => None,
    };
    origin == Some("task-notification")
        || text.is_some_and(|t| t.trim_start().starts_with("<task-notification>"))
}

/// Anonymised transcript lines in Claude Code's shapes, for tests here and the mobile fixtures.
#[doc(hidden)]
pub mod sample {
    use serde_json::{json, Value};

    fn row(kind: &str, uuid: &str, content: Value) -> Value {
        json!({
            "parentUuid": null,
            "isSidechain": false,
            "type": kind,
            "uuid": uuid,
            "timestamp": "2026-12-11T10:00:00.000Z",
            "sessionId": "00000000-0000-4000-8000-000000000001",
            "cwd": "/Users/me/src/app",
            "message": {"role": kind, "content": content},
        })
    }

    /// A short session: a prompt, thinking, text, and one call of each common tool with results.
    pub fn session() -> Vec<Value> {
        let mut rows = vec![
            json!({"type": "permission-mode", "permissionMode": "default"}),
            row("user", "u1", json!("Fix the login redirect and add a test")),
            json!({"type": "user", "isMeta": true, "uuid": "m1", "message": {"role": "user", "content": "<local-command-caveat>"}}),
            row(
                "assistant",
                "a1",
                json!([
                    {"type": "thinking", "thinking": "The redirect handler drops the next parameter.", "signature": "sig"},
                    {"type": "text", "text": "I'll look at the **redirect handler** first."},
                ]),
            ),
        ];
        let tools: Vec<(&str, Value, Value)> = vec![
            (
                "Bash",
                json!({"command": "cargo test auth", "description": "Run the auth tests"}),
                json!("test result: ok. 12 passed"),
            ),
            (
                "Read",
                json!({"file_path": "/Users/me/src/app/src/auth.rs"}),
                json!("fn redirect() {}"),
            ),
            (
                "Edit",
                json!({"file_path": "/Users/me/src/app/src/auth.rs", "old_string": "fn redirect() {}", "new_string": "fn redirect(next: &str) {}"}),
                json!("The file has been updated."),
            ),
            (
                "Write",
                json!({"file_path": "/Users/me/src/app/tests/redirect.rs", "content": "#[test]\nfn keeps_next() {}\n"}),
                json!("File created"),
            ),
            (
                "Grep",
                json!({"pattern": "redirect", "path": "src"}),
                json!("src/auth.rs\nsrc/routes.rs"),
            ),
            ("Glob", json!({"pattern": "**/*.rs"}), json!("src/auth.rs")),
            (
                "WebFetch",
                json!({"url": "https://example.com/docs", "prompt": "summarise"}),
                json!("The docs say ..."),
            ),
            (
                "WebSearch",
                json!({"query": "oauth redirect next parameter"}),
                json!("Results ..."),
            ),
            (
                "TodoWrite",
                json!({"todos": [
                    {"content": "Fix redirect", "status": "completed", "activeForm": "Fixing redirect"},
                    {"content": "Add test", "status": "in_progress", "activeForm": "Adding test"},
                ]}),
                json!("Todos updated"),
            ),
        ];
        for (i, (name, input, result)) in tools.into_iter().enumerate() {
            let id = format!("toolu_{i:02}");
            rows.push(row(
                "assistant",
                &format!("a-tool-{i}"),
                json!([
                    {"type": "tool_use", "id": id, "name": name, "input": input},
                ]),
            ));
            rows.push(row(
                "user",
                &format!("u-tool-{i}"),
                json!([
                    {"type": "tool_result", "tool_use_id": id, "content": result},
                ]),
            ));
        }
        // A subagent: the call, and its result naming the subagent.
        rows.push(row("assistant", "a-agent", json!([
            {"type": "tool_use", "id": "toolu_agent", "name": "Agent", "input": {"description": "Find callers", "prompt": "Find every caller of redirect", "subagent_type": "Explore"}},
        ])));
        let mut res = row(
            "user",
            "u-agent",
            json!([
                {"type": "tool_result", "tool_use_id": "toolu_agent", "content": [{"type": "text", "text": "Two callers: login and logout."}]},
            ]),
        );
        res["toolUseResult"] = json!({"agentId": "a0000000000000001", "status": "completed"});
        rows.push(res);
        // A failed command, a pasted image, a secret, and a question.
        rows.push(row("assistant", "a-fail", json!([
            {"type": "tool_use", "id": "toolu_fail", "name": "Bash", "input": {"command": "curl -H 'Authorization: Bearer abcdef123456' https://example.com"}},
        ])));
        rows.push(row("user", "u-fail", json!([
            {"type": "tool_result", "tool_use_id": "toolu_fail", "is_error": true, "content": "Exit code 7"},
        ])));
        rows.push(row("user", "u-image", json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
            {"type": "text", "text": "This is what I see"},
        ])));
        rows.push(row("assistant", "a-ask", json!([
            {"type": "tool_use", "id": "toolu_ask", "name": "AskUserQuestion", "input": {"questions": [{
                "question": "Which redirect should win?", "header": "Redirect", "multiSelect": false,
                "options": [
                    {"label": "The next parameter (Recommended)", "description": "Keeps deep links working"},
                    {"label": "The home page", "description": "Simplest"},
                ],
            }]}},
        ])));
        rows.push(row("assistant", "a-plan", json!([
            {"type": "tool_use", "id": "toolu_plan", "name": "ExitPlanMode", "input": {"plan": "1. Keep `next`\n2. Add a test"}},
        ])));
        rows.push(row("assistant", "a-mcp", json!([
            {"type": "tool_use", "id": "toolu_mcp", "name": "mcp__example__lookup", "input": {"id": 7}},
        ])));
        rows
    }

    /// A session that gets a message while it works (Claude Code queues it and hands it over
    /// with the next tool result) and is then compacted: the compaction's boundary and summary,
    /// and the turn that goes on after it. Also a queued task notification, which is not shown.
    pub fn queued_and_compacted() -> Vec<Value> {
        let mut rows = vec![
            row("user", "q-u1", json!("Tidy up the settings screen")),
            row(
                "assistant",
                "q-a1",
                json!([
                    {"type": "tool_use", "id": "toolu_q1", "name": "Bash", "input": {"command": "npm test settings", "description": "Run the settings tests"}},
                ]),
            ),
            row(
                "user",
                "q-r1",
                json!([
                    {"type": "tool_result", "tool_use_id": "toolu_q1", "content": "12 passed"},
                ]),
            ),
            json!({
                "parentUuid": "q-r1", "isSidechain": false, "type": "attachment", "uuid": "q-queued",
                "timestamp": "2026-12-11T10:01:00.000Z",
                "attachment": {
                    "type": "queued_command", "prompt": "Also rename the tab to Preferences",
                    "source_uuid": "00000000-0000-4000-8000-0000000000aa", "commandMode": "prompt",
                    "origin": {"kind": "human"}, "humanTurn": true,
                    "timestamp": "2026-12-11T10:01:00.000Z",
                },
            }),
            json!({
                "parentUuid": "q-queued", "isSidechain": false, "type": "attachment", "uuid": "q-note",
                "timestamp": "2026-12-11T10:01:01.000Z",
                "attachment": {
                    "type": "queued_command", "prompt": "<task-notification><task-id>t9</task-id></task-notification>",
                    "commandMode": "task-notification", "origin": {"kind": "task-notification"},
                },
            }),
            row(
                "assistant",
                "q-a2",
                json!([{"type": "text", "text": "Renamed the tab to Preferences too."}]),
            ),
            json!({
                "parentUuid": null, "logicalParentUuid": "q-a2", "isSidechain": false,
                "type": "system", "subtype": "compact_boundary", "content": "Conversation compacted",
                "level": "info", "uuid": "q-compact", "timestamp": "2026-12-11T10:05:00.000Z",
                "compactMetadata": {"trigger": "manual", "preTokens": 120_500, "postTokens": 9_200, "durationMs": 31_000},
            }),
        ];
        let mut summary = row(
            "user",
            "q-summary",
            json!("This session is being continued from a previous conversation that ran out of context.\n\n## Summary\n\n1. **Primary request**: tidy up the settings screen.\n2. **Done**: the tests pass; the tab is now *Preferences*.\n3. **Next**: none."),
        );
        summary["isCompactSummary"] = json!(true);
        summary["isVisibleInTranscriptOnly"] = json!(true);
        rows.push(summary);
        let mut images = json!({
            "parentUuid": "q-summary", "isSidechain": false, "type": "attachment", "uuid": "q-queued-image",
            "timestamp": "2026-12-11T10:06:00.000Z",
            "attachment": {
                "type": "queued_command", "commandMode": "prompt", "origin": {"kind": "human"},
                "prompt": [
                    {"type": "text", "text": "Here is how it looks now"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}},
                ],
            },
        });
        images["imagePasteIds"] = json!([1]);
        rows.push(images);
        rows.push(row(
            "assistant",
            "q-a3",
            json!([{"type": "text", "text": "Thanks, the spacing looks right."}]),
        ));
        // One chain, as Claude Code writes it: each row's parent is the row before, but the
        // compaction's, which names it only as its logical parent.
        let mut prev = Value::Null;
        for r in &mut rows {
            if r["subtype"] != "compact_boundary" {
                r["parentUuid"] = prev.clone();
            }
            prev = r["uuid"].clone();
        }
        rows
    }

    /// The subagent's own transcript.
    pub fn subagent() -> Vec<Value> {
        let mut a = row("user", "s1", json!("Find every caller of redirect"));
        a["isSidechain"] = json!(true);
        a["agentId"] = json!("a0000000000000001");
        let mut b = row(
            "assistant",
            "s2",
            json!([
                {"type": "tool_use", "id": "toolu_s1", "name": "Grep", "input": {"pattern": "redirect("}},
            ]),
        );
        b["isSidechain"] = json!(true);
        b["agentId"] = json!("a0000000000000001");
        vec![a, b]
    }

    pub fn jsonl(rows: &[Value]) -> String {
        rows.iter().map(|r| format!("{r}\n")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn every_block_kind_comes_through_redacted() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "s.jsonl", &sample::jsonl(&sample::session()));
        let page = page_before(&p, None, Some(200), None).unwrap();
        assert_eq!(page.before, None, "the whole file fits");
        assert_eq!(page.after, std::fs::metadata(&p).unwrap().len());
        let e = &page.entries;
        assert_eq!(e[0].role, "user");
        assert_eq!(e[0].uuid, "u1");
        assert!(e.iter().all(|x| x.uuid != "m1"), "meta rows are skipped");
        assert!(
            matches!(&e[1].blocks[0], Block::Thinking { text, .. } if text.contains("next parameter"))
        );
        assert!(
            matches!(&e[1].blocks[1], Block::Text { text, .. } if text.contains("**redirect handler**"))
        );
        let names: Vec<&str> = e
            .iter()
            .flat_map(|x| &x.blocks)
            .filter_map(|b| match b {
                Block::ToolUse { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        for n in [
            "Bash",
            "Read",
            "Edit",
            "Write",
            "Grep",
            "Glob",
            "WebFetch",
            "WebSearch",
            "TodoWrite",
            "Agent",
            "AskUserQuestion",
            "ExitPlanMode",
            "mcp__example__lookup",
        ] {
            assert!(names.contains(&n), "{n} missing");
        }
        let all = serde_json::to_string(&page).unwrap();
        assert!(!all.contains("abcdef123456"), "secrets are masked");
        assert!(!all.contains("iVBORw0KGgo"), "image data is not sent");
        let agent = e.iter().flat_map(|x| &x.blocks).find_map(|b| match b {
            Block::ToolResult {
                tool_use_id,
                agent_id,
                ..
            } if tool_use_id == "toolu_agent" => agent_id.clone(),
            _ => None,
        });
        assert_eq!(agent.as_deref(), Some("a0000000000000001"));
        let failed = e
            .iter()
            .flat_map(|x| &x.blocks)
            .any(|b| matches!(b, Block::ToolResult { is_error: true, .. }));
        assert!(failed);
        assert!(e
            .iter()
            .flat_map(|x| &x.blocks)
            .any(|b| matches!(b, Block::Image { media_type } if media_type == "image/png")));
    }

    #[test]
    fn pages_back_and_resumes_forward_without_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(dir.path(), "s.jsonl", &sample::jsonl(&sample::session()));
        let full = page_before(&p, None, Some(200), None).unwrap().entries;
        let newest = page_before(&p, None, Some(5), None).unwrap();
        assert_eq!(newest.entries.len(), 5);
        assert_eq!(newest.entries, full[full.len() - 5..]);
        let older = page_before(&p, newest.before, Some(5), None).unwrap();
        assert_eq!(older.entries, full[full.len() - 10..full.len() - 5]);
        // Forward from the start in small pages reaches the same entries.
        let mut got = Vec::new();
        let mut after = 0;
        loop {
            let pg = page_after(&p, after, Some(4), None).unwrap();
            got.extend(pg.entries);
            after = pg.after;
            if !pg.more {
                break;
            }
        }
        assert_eq!(got, full);
        assert_eq!(after, std::fs::metadata(&p).unwrap().len());
    }

    #[test]
    fn a_line_being_written_waits_and_a_rewritten_file_resets() {
        let dir = tempfile::tempdir().unwrap();
        let rows = sample::session();
        let p = write(dir.path(), "s.jsonl", &sample::jsonl(&rows[..2]));
        let start = page_after(&p, 0, None, None).unwrap();
        assert_eq!(start.entries.len(), 1);
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        let next = rows[3].to_string();
        f.write_all(&next.as_bytes()[..10]).unwrap();
        let partial = page_after(&p, start.after, None, None).unwrap();
        assert!(partial.entries.is_empty());
        assert_eq!(partial.after, start.after, "a partial line is not consumed");
        f.write_all(format!("{}\n", &next[10..]).as_bytes())
            .unwrap();
        let done = page_after(&p, start.after, None, None).unwrap();
        assert_eq!(done.entries.len(), 1);
        assert_eq!(done.entries[0].uuid, "a1");
        let reset = page_after(&p, 1 << 30, None, None).unwrap();
        assert!(reset.reset);
        assert_eq!(reset.entries.len(), 2);
    }

    #[test]
    fn task_notification_meta_rows_are_kept_and_marked() {
        let by_origin = r#"{"type":"user","isMeta":true,"uuid":"n1","origin":{"kind":"task-notification"},"promptSource":"system","message":{"role":"user","content":"Task done"}}"#;
        let e = entry(by_origin, 0, Some("a1")).unwrap();
        assert!(e.meta);
        assert_eq!(e.origin.as_deref(), Some("task-notification"));
        assert_eq!(e.prompt_source.as_deref(), Some("system"));
        let by_text = r#"{"type":"user","isMeta":true,"uuid":"n2","message":{"role":"user","content":[{"type":"text","text":"  <task-notification><task-id>t1</task-id></task-notification>"}]}}"#;
        let e = entry(by_text, 0, None).unwrap();
        assert!(e.meta);
        assert_eq!(e.origin, None);
        let as_string = r#"{"type":"user","isMeta":true,"uuid":"n3","message":{"role":"user","content":"<task-notification>x</task-notification>"}}"#;
        assert!(entry(as_string, 0, None).unwrap().meta);
        // A plain-string origin is taken as it is.
        let plain =
            r#"{"type":"user","uuid":"p","origin":"cli","message":{"role":"user","content":"hi"}}"#;
        let e = entry(plain, 0, None).unwrap();
        assert_eq!(e.origin.as_deref(), Some("cli"));
        assert!(!e.meta);
        for l in [by_origin, by_text, as_string] {
            assert!(may_be_message(l.as_bytes()), "{l}");
        }
    }

    #[test]
    fn queued_messages_come_through_marked() {
        let rows = sample::queued_and_compacted();
        let mut entries = Vec::new();
        for r in &rows {
            let line = r.to_string();
            assert!(
                may_be_message(line.as_bytes()) || may_be_queued_or_compact(line.as_bytes()),
                "{line}"
            );
            entries.extend(entry_at(line.as_bytes(), 0, None));
        }
        let queued: Vec<_> = entries.iter().filter(|e| e.queued).collect();
        assert_eq!(
            queued.len(),
            2,
            "the task notification is not a queued message"
        );
        assert_eq!(queued[0].uuid, "q-queued");
        assert_eq!(queued[0].role, "user");
        assert_eq!(queued[0].origin.as_deref(), Some("human"));
        assert_eq!(queued[0].at.as_deref(), Some("2026-12-11T10:01:00.000Z"));
        assert!(
            matches!(&queued[0].blocks[..], [Block::Text { text, .. }] if text == "Also rename the tab to Preferences")
        );
        // Content blocks: the text and the pasted image.
        assert!(matches!(
            &queued[1].blocks[..],
            [Block::Text { .. }, Block::Image { media_type }] if media_type == "image/png"
        ));
        let v = serde_json::to_value(queued[0]).unwrap();
        assert_eq!(v["queued"], true);
        // Not a queued message: other agents' and the coordinator's, meta ones, an empty prompt.
        for att in [
            json!({"type": "queued_command", "prompt": "x", "origin": {"kind": "coordinator"}, "isMeta": true}),
            json!({"type": "queued_command", "prompt": "x", "origin": {"kind": "peer"}}),
            json!({"type": "queued_command", "prompt": "x"}),
            json!({"type": "queued_command", "prompt": "  ", "commandMode": "prompt"}),
            json!({"type": "queued_command", "prompt": "x", "commandMode": "prompt", "origin": {"kind": "task-notification"}}),
            json!({"type": "file", "content": "x"}),
        ] {
            let line = json!({"type": "attachment", "uuid": "x", "attachment": att}).to_string();
            assert!(entry(&line, 0, None).is_none(), "{line}");
        }
        // Older shapes: a human origin without a mode, a prompt mode without an origin.
        for att in [
            json!({"type": "queued_command", "prompt": "x", "origin": {"kind": "human"}}),
            json!({"type": "queued_command", "prompt": "x", "commandMode": "prompt"}),
        ] {
            let line = json!({"type": "attachment", "uuid": "x", "attachment": att}).to_string();
            assert!(entry(&line, 0, None).is_some_and(|e| e.queued), "{line}");
        }
        // An image sent from the phone waits in the queue as its path: an image, not the path.
        let att = json!({"type": "queued_command", "commandMode": "prompt",
            "prompt": "[Image #1] look [Image: source: /tmp/pooltime-images/ab-1.jpg] [Image: source: /tmp/pooltime-images/ab-2.PNG]"});
        let line = json!({"type": "attachment", "uuid": "x", "attachment": att}).to_string();
        let e = entry(&line, 0, None).unwrap();
        assert!(matches!(
            &e.blocks[..],
            [Block::Text { text, .. }, Block::Image { media_type: a }, Block::Image { media_type: b }]
                if text == "[Image #1] look" && a == "image/jpeg" && b == "image/png"
        ));
        let att = json!({"type": "queued_command", "commandMode": "prompt",
            "prompt": "[Image: source: /tmp/pooltime-images/ab-1.webp]"});
        let line = json!({"type": "attachment", "uuid": "x", "attachment": att}).to_string();
        let e = entry(&line, 0, None).unwrap();
        assert!(
            matches!(&e.blocks[..], [Block::Image { media_type }] if media_type == "image/webp")
        );
        // An ordinary prompt is not marked.
        let plain = entry(&rows[0].to_string(), 0, None).unwrap();
        assert!(!serde_json::to_value(&plain)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("queued"));
    }

    #[test]
    fn a_page_can_start_at_a_time() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("t.jsonl");
        let row = |n: u32, parent: Option<u32>, text: &str| {
            json!({"type": "assistant", "uuid": format!("u{n}"),
                "parentUuid": parent.map(|p| format!("u{p}")),
                "timestamp": format!("2026-12-01T10:0{n}:00.500Z"),
                "message": {"role": "assistant", "id": format!("m{n}"),
                    "content": [{"type": "text", "text": text}]}})
            .to_string()
        };
        let quoted = r#"it says "timestamp":"2026-12-01T23:00:00Z" there"#;
        let rows = [
            row(1, None, quoted),
            row(2, Some(1), "Are you happy?"),
            row(3, Some(2), "Merged."),
            row(4, Some(3), "Done."),
        ];
        std::fs::write(&p, rows.join("\n") + "\n").unwrap();
        let ms = |s: &str| super::super::state::parse_iso_ms(s).unwrap();
        let ids = |at: u64, limit| {
            let page = page_at(&p, at, limit, None).unwrap();
            let ids: Vec<String> = page.entries.iter().map(|e| e.uuid.clone()).collect();
            (ids.join(" "), page.more, page.before.is_some())
        };
        let asked = ms("2026-12-01T10:02:00.500Z");
        assert_eq!(ids(asked, None), ("u2 u3 u4".into(), false, true));
        assert_eq!(ids(asked, Some(2)), ("u2 u3".into(), true, true));
        assert_eq!(ids(asked - 1, Some(1)), ("u2".into(), true, true));
        assert_eq!(ids(0, None), ("u1 u2 u3 u4".into(), false, false));
        assert_eq!(ids(asked + 3_600_000, None), (String::new(), false, true));
        // Older entries are a page before it, as from any page.
        let page = page_at(&p, asked, None, None).unwrap();
        let older = page_before(&p, page.before, None, None).unwrap();
        assert_eq!(older.entries.len(), 1);
    }

    #[test]
    fn a_reply_taken_at_the_end_of_a_turn_shows_its_images_not_their_paths() {
        let user = |content: &str, origin: &str| {
            json!({"type": "user", "uuid": "u", "promptSource": "queued", "origin": {"kind": origin},
                "message": {"role": "user", "content": content}})
            .to_string()
        };
        // An image reply from the phone or a view, taken when the turn ended: an ordinary row.
        let e = entry(
            &user("[Image #1] look\n[Image #2] [Image: source: /var/folders/x/T/pooltime-images/0a1b2c3d4e5f6a7b-1.jpg] [Image: source: /tmp/pooltime-images/ab-2.PNG]", "human"),
            0,
            None,
        )
        .unwrap();
        assert!(matches!(
            &e.blocks[..],
            [Block::Text { text, .. }, Block::Image { media_type: a }, Block::Image { media_type: b }]
                if text == "[Image #1] look\n[Image #2]" && a == "image/jpeg" && b == "image/png"
        ));
        let e = entry(
            &user("[Image: source: /tmp/pooltime-images/ab-1.webp]", "human"),
            0,
            None,
        )
        .unwrap();
        assert!(
            matches!(&e.blocks[..], [Block::Image { media_type }] if media_type == "image/webp")
        );
        // Typed text that only looks like one keeps its words: not at the end, not the agent's
        // folder or file name, or not a person's row.
        for (content, origin) in [
            (
                "see [Image: source: /tmp/pooltime-images/ab-1.png] first",
                "human",
            ),
            ("[Image: source: /tmp/shots/ab-1.png]", "human"),
            ("[Image: source: /tmp/pooltime-images/notes.png]", "human"),
            ("[Image: source: /tmp/pooltime-images/ab-1.pdf]", "human"),
            ("[Image: source: /tmp/pooltime-images/ab-1.png]", "peer"),
        ] {
            let e = entry(&user(content, origin), 0, None).unwrap();
            assert!(
                matches!(&e.blocks[..], [Block::Text { text, .. }] if text == content),
                "{content}"
            );
        }
    }

    #[test]
    fn a_compaction_is_one_entry_and_its_summary_is_marked() {
        let rows = sample::queued_and_compacted();
        let line = |uuid: &str| rows.iter().find(|r| r["uuid"] == uuid).unwrap().to_string();
        let boundary = entry_at(line("q-compact").as_bytes(), 7, None).unwrap();
        assert_eq!(boundary.role, "system");
        assert!(boundary.blocks.is_empty());
        assert_eq!(
            boundary.compact,
            Some(Compaction {
                trigger: Some("manual".into()),
                pre_tokens: Some(120_500),
                post_tokens: Some(9_200),
            })
        );
        let summary = entry(&line("q-summary"), 0, None).unwrap();
        assert!(summary.compact_summary);
        assert_eq!(summary.role, "user");
        // Other system rows still say nothing; a boundary without metadata still counts.
        let other = r#"{"type":"system","subtype":"turn_duration","uuid":"s","durationMs":5}"#;
        assert!(entry(other, 0, None).is_none());
        let bare = r#"{"type":"system","subtype":"compact_boundary","uuid":"s"}"#;
        assert_eq!(
            entry(bare, 0, None).unwrap().compact,
            Some(Compaction::default())
        );
    }

    #[test]
    fn a_page_holds_queued_messages_and_the_compaction_in_file_order() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(
            dir.path(),
            "s.jsonl",
            &sample::jsonl(&sample::queued_and_compacted()),
        );
        let page = page_after(&p, 0, None, None).unwrap();
        let kinds: Vec<String> = page
            .entries
            .iter()
            .map(
                |e| match (e.queued, e.compact_summary, e.compact.is_some()) {
                    (true, _, _) => "queued".to_owned(),
                    (_, true, _) => "summary".to_owned(),
                    (_, _, true) => "compact".to_owned(),
                    _ => e.role.clone(),
                },
            )
            .collect();
        assert_eq!(
            kinds,
            [
                "user",
                "assistant",
                "user",
                "queued",
                "assistant",
                "compact",
                "summary",
                "queued",
                "assistant"
            ]
        );
    }

    #[test]
    fn other_meta_rows_are_dropped() {
        let rows = [
            r#"{"type":"user","isMeta":true,"uuid":"m","message":{"role":"user","content":"<local-command-caveat>"}}"#,
            r#"{"type":"user","isMeta":true,"uuid":"m","origin":{"kind":"human"},"message":{"role":"user","content":[{"type":"text","text":"note <task-notification>"}]}}"#,
        ];
        for l in rows {
            assert!(entry(l, 0, None).is_none(), "{l}");
            assert!(entry(l, 0, Some("a1")).is_none(), "{l}");
        }
        // An ordinary row says nothing about origin, source or meta on the wire.
        let e = entry(
            r#"{"type":"user","uuid":"u","message":{"content":"hi"}}"#,
            0,
            None,
        )
        .unwrap();
        let v = serde_json::to_value(&e).unwrap();
        for k in ["origin", "prompt_source", "meta"] {
            assert!(v.get(k).is_none(), "{k} was sent");
        }
    }

    #[test]
    fn sidechain_rows_are_kept_only_in_subagent_files() {
        let rows = sample::subagent();
        let line = rows[0].to_string();
        assert!(entry(&line, 0, None).is_none());
        let e = entry(&line, 0, Some("a0000000000000001")).unwrap();
        assert_eq!(e.agent_id.as_deref(), Some("a0000000000000001"));
        assert_eq!(
            subagent_id(Path::new("/x/s/subagents/agent-a0000000000000001.jsonl")).as_deref(),
            Some("a0000000000000001")
        );
        assert_eq!(
            subagent_dir(Path::new("/p/s.jsonl")),
            Path::new("/p/s/subagents")
        );
    }

    /// The straightforward `page_before`: every window read and every line parsed in full.
    fn reference_page_before(
        path: &Path,
        before: Option<u64>,
        limit: Option<u32>,
        agent_id: Option<&str>,
        first_window: u64,
        max_scan: u64,
    ) -> TranscriptPage {
        let limit = page_limit(limit);
        let buf_all = std::fs::read(path).unwrap();
        let len = buf_all.len() as u64;
        let end = before.map_or(len, |b| b.min(len));
        let mut window = first_window;
        loop {
            let start = end.saturating_sub(window);
            let buf = &buf_all[start as usize..end as usize];
            let first = if start == 0 {
                0
            } else {
                buf.iter()
                    .position(|&b| b == b'\n')
                    .map_or(buf.len(), |i| i + 1)
            };
            let last = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
            let mut all = Vec::new();
            let mut pos = first;
            while pos < last {
                let nl = pos + buf[pos..last].iter().position(|&b| b == b'\n').unwrap();
                let off = start + pos as u64;
                if let Some(e) = entry(&String::from_utf8_lossy(&buf[pos..nl]), off, agent_id) {
                    all.push(e);
                }
                pos = nl + 1;
            }
            let some = start + (first as u64) < end;
            if !(all.len() >= limit || start == 0 || (window >= max_scan && some)) {
                window *= 2;
                continue;
            }
            let total = all.len();
            let (mut bytes, mut keep) = (0, 0);
            for e in all.iter().rev() {
                bytes += size_of(e);
                if keep > 0 && (keep >= limit || bytes > MAX_PAGE_BYTES) {
                    break;
                }
                keep += 1;
            }
            let entries: Vec<TranscriptEntry> = all.into_iter().skip(total - keep).collect();
            let before = if start == 0 && keep == total {
                None
            } else {
                Some(entries.first().map_or(start + first as u64, |e| e.offset))
            };
            return TranscriptPage {
                entries,
                before,
                after: start + last.max(first) as u64,
                more: false,
                reset: false,
                agent_id: agent_id.map(str::to_owned),
            };
        }
    }

    #[test]
    fn paging_back_matches_the_straightforward_reading() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let sizes = synth::Sizes {
            small: 150,
            big_min: 1_500,
            big_max: 12_000,
        };
        synth::write(&p, 120_000, &sizes, 3);
        // A line still being written at the end.
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(br#"{"type":"user","message":{"content":"half"#)
            .unwrap();
        let text = std::fs::read(&p).unwrap();
        let len = text.len() as u64;
        let starts: Vec<u64> = std::iter::once(0)
            .chain(
                text.iter()
                    .enumerate()
                    .filter(|(_, &b)| b == b'\n')
                    .map(|(i, _)| i as u64 + 1),
            )
            .collect();
        let mut r = synth::Rng::new(11);
        let mut befores: Vec<Option<u64>> = vec![None, Some(0), Some(1), Some(len + 9)];
        for _ in 0..20 {
            befores.push(Some(starts[r.below(starts.len())]));
            befores.push(Some(r.below(len as usize) as u64));
        }
        for (first_window, max_scan) in [(64, 2_048), (700, 50_000), (5_000, 200_000)] {
            for &before in &befores {
                for limit in [Some(1), Some(7), None] {
                    let want =
                        reference_page_before(&p, before, limit, None, first_window, max_scan);
                    let got = page_before_in(
                        &Keep::of(&p, None),
                        &p,
                        before,
                        limit,
                        None,
                        first_window,
                        max_scan,
                    )
                    .unwrap();
                    assert_eq!(got, want, "{before:?} {limit:?} {first_window} {max_scan}");
                }
            }
        }
        // And a page of a subagent's file, where sidechain rows count.
        let sub = write(dir.path(), "a.jsonl", &sample::jsonl(&sample::subagent()));
        let agent = Some("a0000000000000001");
        let want = reference_page_before(&sub, None, None, agent, 64, 1024);
        assert_eq!(
            page_before_in(&Keep::All, &sub, None, None, agent, 64, 1024).unwrap(),
            want
        );
        assert_eq!(want.entries.len(), 2);
    }

    /// A row larger than what one page looks at (pictures, say) is not where the conversation begins.
    #[test]
    fn what_is_before_a_row_larger_than_a_scan_is_reached() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("s.jsonl");
        let row = |t: &str| format!("{}\n", json!({"type": "user", "message": {"content": t}}));
        let text = [row("first"), row(&"x".repeat(9_000)), row("last")].concat();
        std::fs::write(&p, text).unwrap();
        let (mut before, mut seen) = (None, 0);
        loop {
            let keep = Keep::of(&p, None);
            let page = page_before_in(&keep, &p, before, Some(1), None, 64, 1_024).unwrap();
            seen += page.entries.len();
            let Some(b) = page.before else { break };
            assert!(before.is_none_or(|last| b < last), "stuck at {b}");
            before = Some(b);
        }
        assert_eq!(seen, 3);
    }

    #[test]
    fn only_lines_that_cannot_be_messages_are_skipped_unread() {
        let skipped = [
            r#"{"type":"progress","data":{"type":"user","message":{"content":"x"}}}"#,
            r#"{"data":"\"type\":\"user\"","type":"system"}"#,
            r#" { "type" : "summary" , "summary" : "s" } "#,
            r#"{"parentUuid":null,"type":"queue-operation","content":[1,{"a":"}"}],"n":-1.5e3}"#,
            r#"{"type":1,"message":{"content":"x"}}"#,
            r#"{"message":{"content":"x"}}"#,
            "{}",
        ];
        for l in skipped {
            assert!(!may_be_message(l.as_bytes()), "{l}");
            assert!(entry(l, 0, None).is_none(), "{l}");
        }
        let kept = [
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"uuid":"u","type" :"assistant","message":{"content":"hi"}}"#,
            r#"{"type":"progress","type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"user","message":{"content":"hi"}}"#,
            r#"{"type":"progress","data":"unterminated"#,
            r#"["type","user"]"#,
            "not json",
            "",
        ];
        for l in kept {
            assert!(may_be_message(l.as_bytes()), "{l}");
        }
        // Escaped keys and types are real messages to serde, so they must be parsed.
        assert!(entry(kept[3], 0, None).is_some());
        assert!(entry(kept[4], 0, None).is_some());
        // Every made-up and sample line: a skipped one is never an entry.
        let mut r = synth::Rng::new(5);
        let sizes = synth::Sizes {
            small: 200,
            big_min: 1_000,
            big_max: 5_000,
        };
        let mut lines: Vec<String> = (0..2_000).map(|n| synth::line(&mut r, n, &sizes)).collect();
        lines.extend(sample::session().iter().map(|v| v.to_string()));
        lines.extend(sample::subagent().iter().map(|v| v.to_string()));
        let mut skips = 0;
        for l in &lines {
            if !may_be_message(l.as_bytes()) {
                skips += 1;
                assert!(entry(l, 0, Some("a")).is_none(), "{l}");
            } else if entry(l, 0, None).is_none() {
                // Meta rows and the like are parsed and then skipped.
                assert!(
                    l.contains(r#""type":"user""#) || l.contains(r#""type":"assistant""#),
                    "{l}"
                );
            }
        }
        assert!(skips > 500, "{skips}");
    }

    #[test]
    fn dead_branches_are_never_paged() {
        use crate::fleet::claude::chain::sample as b;
        let dir = tempfile::tempdir().unwrap();
        let rows = b::branched();
        let p = write(dir.path(), "s.jsonl", &b::jsonl(&rows));
        let uuids = |page: &TranscriptPage| -> Vec<String> {
            page.entries.iter().map(|e| e.uuid.clone()).collect()
        };
        let all = page_before(&p, None, Some(200), None).unwrap();
        let want: Vec<String> = [1, 3, 5, 4, 6, 7, 10, 12, 11, 13, 14, 30, 32]
            .iter()
            .map(|n| b::u(*n))
            .collect();
        assert_eq!(uuids(&all), want);
        // Forward pages agree, and so do small pages back.
        let fwd = page_after(&p, 0, Some(200), None).unwrap();
        assert_eq!(uuids(&fwd), want);
        let newest = page_before(&p, None, Some(2), None).unwrap();
        assert_eq!(uuids(&newest), want[want.len() - 2..]);
        let older = page_before(&p, newest.before, Some(3), None).unwrap();
        assert_eq!(uuids(&older), want[want.len() - 5..want.len() - 2]);
        // A subagent file is taken whole.
        let sub = page_before(&p, None, Some(200), Some("a1")).unwrap();
        assert!(uuids(&sub).contains(&b::u(21)));
    }

    #[test]
    fn a_reader_from_before_a_rewind_gets_the_newest_page_as_a_reset() {
        use crate::fleet::claude::chain::sample as b;
        let dir = tempfile::tempdir().unwrap();
        let rows = b::branched();
        // The view has read up to the end of the (later dead) second turn.
        let p = write(dir.path(), "s.jsonl", &b::jsonl(&rows[..18]));
        let seen = page_after(&p, 0, Some(200), None).unwrap();
        assert!(seen.entries.iter().any(|e| e.uuid == b::u(21)));
        assert!(!must_reset(&p, seen.after));
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b::jsonl(&rows[18..]).as_bytes()).unwrap();
        assert!(must_reset(&p, seen.after));
        let next = page_after(&p, seen.after, None, None).unwrap();
        assert!(next.reset);
        assert!(next.entries.iter().all(|e| e.uuid != b::u(21)));
        assert_eq!(next.entries.last().unwrap().uuid, b::u(32));
        assert_eq!(next.after, std::fs::metadata(&p).unwrap().len());
        // From the new end on, nothing to reset.
        let after = page_after(&p, next.after, None, None).unwrap();
        assert!(!after.reset && after.entries.is_empty());
        assert!(!must_reset(&p, next.after));
    }

    #[test]
    fn long_strings_are_capped_at_a_char_boundary() {
        let long = "é".repeat(MAX_TEXT);
        let line = serde_json::json!({"type": "assistant", "uuid": "x", "message": {"content": [{"type": "text", "text": long}]}}).to_string();
        let e = entry(&line, 0, None).unwrap();
        match &e.blocks[0] {
            Block::Text { text, truncated } => {
                assert!(*truncated);
                assert!(text.len() <= MAX_TEXT + '…'.len_utf8());
            }
            b => panic!("{b:?}"),
        }
    }

    /// Made-up transcripts in Claude Code's shapes, with line sizes drawn from `sizes`.
    mod synth {
        use serde_json::{json, Value};

        /// Line sizes (bytes, roughly) of the made-up rows.
        pub struct Sizes {
            pub small: usize,
            pub big_min: usize,
            pub big_max: usize,
        }

        pub const REAL: Sizes = Sizes {
            small: 2_000,
            big_min: 200_000,
            big_max: 2_000_000,
        };

        pub struct Rng(u64);

        impl Rng {
            pub fn new(seed: u64) -> Rng {
                Rng(seed.wrapping_mul(6364136223846793005).wrapping_add(1))
            }
            pub fn next(&mut self) -> u64 {
                self.0 = self
                    .0
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                self.0 >> 33
            }
            pub fn below(&mut self, n: usize) -> usize {
                (self.next() % n.max(1) as u64) as usize
            }
            fn between(&mut self, lo: usize, hi: usize) -> usize {
                lo + self.below(hi.saturating_sub(lo) + 1)
            }
        }

        const WORDS: &[&str] = &[
            "the",
            "redirect",
            "handler",
            "drops",
            "next",
            "parameter",
            "fn",
            "let",
            "cargo",
            "test",
            "passed",
            "\"quoted\"",
            "line\nbreak",
            "tab\there",
            "é",
            "→",
            "ok",
            "src/auth.rs",
            "{",
            "}",
            "[x]",
            "\\path",
            "token",
            "value",
            "if",
            "else",
            "match",
        ];

        fn text(r: &mut Rng, bytes: usize) -> String {
            let mut s = String::with_capacity(bytes + 16);
            while s.len() < bytes {
                s.push_str(WORDS[r.below(WORDS.len())]);
                s.push(' ');
            }
            s
        }

        fn base64ish(r: &mut Rng, bytes: usize) -> String {
            const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::with_capacity(bytes);
            let mut x = r.next();
            for i in 0..bytes {
                if i % 10 == 0 {
                    x = r.next();
                }
                s.push(A[(x as usize >> ((i % 10) * 6)) & 63] as char);
            }
            s
        }

        fn message(kind: &str, n: usize, content: Value) -> Value {
            json!({
                "parentUuid": format!("p-{n}"), "isSidechain": false, "userType": "external",
                "cwd": "/Users/me/src/app", "sessionId": "00000000-0000-4000-8000-000000000001",
                "version": "2.0.0", "gitBranch": "main", "type": kind,
                "message": {"role": kind, "content": content},
                "uuid": format!("{kind}-{n}"), "timestamp": "2026-12-11T10:00:00.000Z",
            })
        }

        /// One made-up line (no newline) for row number `n`.
        pub fn line(r: &mut Rng, n: usize, sz: &Sizes) -> String {
            let k = r.between(sz.small / 8, sz.small * 2);
            let img = r.between(sz.big_min, sz.big_max / 2);
            let row = match r.below(100) {
                0..=4 => message("user", n, json!(text(r, k))),
                5..=19 => message(
                    "assistant",
                    n,
                    json!([
                        {"type": "thinking", "thinking": text(r, k), "signature": "sig"},
                        {"type": "text", "text": text(r, k / 2)},
                    ]),
                ),
                20..=39 => message(
                    "assistant",
                    n,
                    json!([{"type": "tool_use", "id": format!("toolu_{n}"), "name": "Bash",
                        "input": {"command": text(r, k / 4), "description": "Run it"}}]),
                ),
                40..=59 => {
                    let big = r.below(25) == 0;
                    let len = if big {
                        r.between(sz.big_min, sz.big_max)
                    } else {
                        k * 3
                    };
                    let mut row = message(
                        "user",
                        n,
                        json!([{"type": "tool_result", "tool_use_id": format!("toolu_{n}"),
                            "content": text(r, len), "is_error": r.below(20) == 0}]),
                    );
                    row["toolUseResult"] =
                        json!({"stdout": text(r, len.min(sz.small)), "stderr": ""});
                    row
                }
                60..=61 => message(
                    "user",
                    n,
                    json!([{"type": "tool_result", "tool_use_id": format!("toolu_{n}"), "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png",
                            "data": base64ish(r, img)}},
                        {"type": "text", "text": "screenshot"},
                    ]}]),
                ),
                62..=63 => {
                    let mut row = message("user", n, json!(text(r, k)));
                    row["isMeta"] = json!(true);
                    row
                }
                64..=73 => json!({"type": "attachment", "uuid": format!("att-{n}"),
                    "attachment": {"type": "file", "content": text(r, k * 2)}}),
                74..=81 => json!({"type": "api-request-blob", "uuid": format!("blob-{n}"),
                    "blob": base64ish(r, k * 3)}),
                82..=86 => json!({"type": "api-request", "uuid": format!("req-{n}"),
                    "request": {"model": "m", "messages": [{"role": "user", "content": text(r, k)}]}}),
                87..=90 => {
                    json!({"parentUuid": null, "type": "queue-operation", "operation": "enqueue",
                    "content": text(r, k)})
                }
                91..=94 => {
                    json!({"type": "system", "subtype": "info", "content": text(r, k),
                    "level": "info", "uuid": format!("sys-{n}")})
                }
                95..=96 => json!({"type": "progress", "data": {"type": "agent_progress",
                    "message": {"type": "assistant", "message": {"content": [{"type": "text", "text": text(r, k)}]}}},
                    "uuid": format!("prog-{n}")}),
                97 => {
                    json!({"type": "summary", "summary": "Fixing the redirect", "leafUuid": format!("l-{n}")})
                }
                _ => json!({"type": "file-history-snapshot", "messageId": format!("m-{n}"),
                    "snapshot": {"trackedFileBackups": {"src/auth.rs": {"backupFileName": "x", "version": 1}}}}),
            };
            row.to_string()
        }

        /// A file of at least `bytes` made-up lines.
        pub fn write(path: &std::path::Path, bytes: u64, sz: &Sizes, seed: u64) {
            use std::io::Write;
            let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
            let mut r = Rng::new(seed);
            let (mut n, mut written) = (0, 0u64);
            while written < bytes {
                let l = line(&mut r, n, sz);
                writeln!(f, "{l}").unwrap();
                written += l.len() as u64 + 1;
                n += 1;
            }
            f.flush().unwrap();
        }
    }

    /// This thread's CPU time, so the timings hold up on a busy machine.
    fn cpu_ms() -> f64 {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `t` is a valid timespec for the call to fill.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        t.tv_sec as f64 * 1000.0 + t.tv_nsec as f64 / 1e6
    }

    /// The fastest of seven runs of `f`: (thread CPU ms, wall ms).
    fn ms(mut f: impl FnMut()) -> String {
        let (mut cpu, mut wall) = (f64::MAX, f64::MAX);
        for _ in 0..7 {
            let (c, t) = (cpu_ms(), std::time::Instant::now());
            f();
            wall = wall.min(t.elapsed().as_secs_f64() * 1000.0);
            cpu = cpu.min(cpu_ms() - c);
        }
        format!("{cpu:.1} ms cpu ({wall:.1} ms wall)")
    }

    /// Timings on a 100+ MB made-up transcript:
    /// `cargo test --release --lib transcript_timings -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn transcript_timings() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("big.jsonl");
        synth::write(&p, 120 << 20, &synth::REAL, 7);
        let len = std::fs::metadata(&p).unwrap().len();
        eprintln!("file: {} MB", len >> 20);
        // Warm the page cache so the numbers are about the code, not the disk.
        std::fs::read(&p).unwrap();
        let mut first = None;
        let t = ms(|| first = Some(page_before(&p, None, None, None).unwrap()));
        let first = first.unwrap();
        eprintln!("page_before(end): {t}, {} entries", first.entries.len());
        let mut older = None;
        let t = ms(|| older = Some(page_before(&p, first.before, None, None).unwrap()));
        eprintln!(
            "page_before(next older page): {t}, {} entries",
            older.unwrap().entries.len()
        );
        let mid = page_after(&p, len / 2, Some(1), None).unwrap().after;
        let t = ms(|| drop(page_before(&p, Some(mid), None, None).unwrap()));
        eprintln!("page_before(middle): {t}");
        let t = ms(|| drop(page_before(&p, Some(mid), Some(MAX_PAGE), None).unwrap()));
        eprintln!("page_before(middle, {MAX_PAGE}): {t}");
        let t = ms(|| drop(page_after(&p, first.after, None, None).unwrap()));
        eprintln!("page_after(end): {t}");
        let near = first.entries.first().map_or(0, |e| e.offset);
        let t = ms(|| drop(page_after(&p, near, None, None).unwrap()));
        eprintln!("page_after(first page's start): {t}");
        let t = ms(|| drop(page_after(&p, 0, Some(MAX_PAGE), None).unwrap()));
        eprintln!("page_after(0, {MAX_PAGE}): {t}");

        // The transcript file lookup scans every job's state.json.
        for jobs in [20, 200, 2000] {
            let cfg = dir.path().join(format!("cfg{jobs}"));
            for i in 0..jobs {
                let job = cfg.join("jobs").join(format!("job{i:05}"));
                std::fs::create_dir_all(&job).unwrap();
                let state = serde_json::json!({
                    "sessionId": format!("00000000-0000-4000-8000-{i:012}"),
                    "linkScanPath": "/Users/me/.claude/projects/x/s.jsonl",
                    "notes": "x".repeat(3000),
                });
                std::fs::write(job.join("state.json"), state.to_string()).unwrap();
            }
            let t = ms(|| assert!(job_for_session(&cfg, "missing").is_none()));
            eprintln!("job_for_session over {jobs} jobs (not found): {t}");
        }
    }
}
