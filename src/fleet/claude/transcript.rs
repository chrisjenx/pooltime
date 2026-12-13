//! Transcript pages for fleet views: Claude Code's JSONL turned into
//! [`crate::fleet::transcript`] entries (user and assistant messages; text, thinking, tool calls
//! and results), redacted like [`super::peek`] and capped. Only the live conversation is sent:
//! the dead branches a rewind leaves in the file are skipped ([`super::chain`]). Read
//! defensively: a line this code does not understand is skipped, never an error.

use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::Value;

use super::peek::{job_for_session, read_state, redact, transcript_path};
use super::ClaudeCli;
use crate::fleet::transcript::{Block, TranscriptEntry, TranscriptPage, DEFAULT_PAGE, MAX_PAGE};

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
        let dir = self.resolved_config_dir();
        let sid = session_id.to_owned();
        let found = tokio::task::spawn_blocking(move || job_for_session(&dir, &sid)).await?;
        let job = match found {
            Some(j) => Some(j),
            None => self.job_id_for_session(session_id).await.ok(),
        };
        let (dir, sid) = (self.resolved_config_dir(), session_id.to_owned());
        let main = tokio::task::spawn_blocking(move || {
            let state = job.as_deref().and_then(|j| read_state(&dir, j));
            transcript_path(&dir, &sid, state.as_ref())
        })
        .await?
        .context("no transcript for that session on this machine")?;
        Ok(match agent_id {
            None => main,
            Some(a) => subagent_dir(&main).join(format!("agent-{a}.jsonl")),
        })
    }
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

    fn entry(&self, line: &str, offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
        let e = entry(line, offset, agent_id)?;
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
        if let Some(e) = keep.entry(&String::from_utf8_lossy(&line), pos, agent_id) {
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
    keep: &Keep,
    path: &Path,
    before: Option<u64>,
    limit: Option<u32>,
    agent_id: Option<&str>,
) -> Result<TranscriptPage> {
    let limit = page_limit(limit);
    let mut f = std::fs::File::open(path).context("open the transcript")?;
    let len = f.metadata()?.len();
    let end = before.map_or(len, |b| b.min(len));
    let mut window = FIRST_WINDOW;
    loop {
        let start = end.saturating_sub(window);
        f.seek(SeekFrom::Start(start))?;
        let mut buf = vec![0u8; (end - start) as usize];
        f.read_exact(&mut buf)?;
        // Whole lines only: skip a partial first line (unless at the start) and a partial last one.
        let first = if start == 0 {
            0
        } else {
            match buf.iter().position(|&b| b == b'\n') {
                Some(i) => i + 1,
                None => buf.len(),
            }
        };
        let last = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let mut all = Vec::new();
        let mut pos = first;
        while pos < last {
            let nl = pos
                + buf[pos..last]
                    .iter()
                    .position(|&b| b == b'\n')
                    .unwrap_or(last - pos);
            let off = start + pos as u64;
            if let Some(e) = keep.entry(&String::from_utf8_lossy(&buf[pos..nl]), off, agent_id) {
                all.push(e);
            }
            pos = nl + 1;
        }
        let enough = all.len() >= limit || start == 0 || window >= MAX_SCAN;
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
            Some(entries.first().map_or(start + first as u64, |e| e.offset))
        };
        return Ok(TranscriptPage {
            entries,
            before,
            after: start + last.max(first) as u64,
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

fn clean_text(s: &str, max: usize) -> (String, bool) {
    let mut t = false;
    (cap(&redact(s), max, &mut t), t)
}

/// A tool call's input with every string redacted and capped.
fn clean_input(v: &Value, truncated: &mut bool) -> Value {
    match v {
        Value::String(s) => Value::String(cap(&redact(s), MAX_INPUT_STRING, truncated)),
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

/// One JSONL line as an entry, when it is a user or assistant message with something to show.
pub fn entry(line: &str, offset: u64, agent_id: Option<&str>) -> Option<TranscriptEntry> {
    let row: Value = serde_json::from_str(line.trim_end()).ok()?;
    let role = row.get("type").and_then(Value::as_str)?;
    if role != "user" && role != "assistant" {
        return None;
    }
    let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
    if flag("isMeta") || (agent_id.is_none() && flag("isSidechain")) {
        return None;
    }
    let content = row.pointer("/message/content")?;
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
    if blocks.is_empty() {
        return None;
    }
    let str_of = |k: &str| row.get(k).and_then(Value::as_str).map(str::to_owned);
    Some(TranscriptEntry {
        offset,
        uuid: str_of("uuid").unwrap_or_default(),
        at: str_of("timestamp"),
        role: role.to_owned(),
        agent_id: agent_id.map(str::to_owned).or_else(|| str_of("agentId")),
        blocks,
    })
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
}
