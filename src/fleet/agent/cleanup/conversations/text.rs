//! What is kept of a conversation to learn from: all that was written, questions and their
//! answers, tool calls, errors and results. Not pictures, nor Claude Code's log of its API
//! requests (each repeats the conversation), nor what it adds itself (lists of skills), and of long tool output only the start and the end.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::{json, Map, Value};

/// Longer tool output is cut to its first and last [`END`] characters.
const LONG: usize = 2_000;
const END: usize = 1_000;

/// Records that hold nothing of their own: copies of whole requests, file snapshots, progress.
const DROPPED: [&str; 4] = ["api-request", "file-history", "progress", "call-started"];

/// Fields that repeat what the record says elsewhere, or that only Claude Code can read.
const REPEATED: [&str; 3] = ["rendered", "wireToolInputs", "serverClassifierContext"];

/// Attachments with what Claude Code tells the model by itself, most of them all. Any other kind is
/// kept, new ones too.
const FILLER: [&str; 24] = [
    "agent_listing_delta",
    "auto_mode",
    "auto_mode_rules",
    "command_permissions",
    "compact_file_reference",
    "critical_system_reminder",
    "date",
    "deferred_tools_delta",
    "deferred_tools_record",
    "environment",
    "instructions",
    "invoked_skills",
    "mcp_instructions_delta",
    "model",
    "nested_memory",
    "output_style",
    "output_style_instructions",
    "prompt_snapshot",
    "read_truncation_notice",
    "remote_session_change",
    "session_context",
    "silent_turn_reminder",
    "skill_listing",
    "task_reminder",
];

/// Attachments with the user's own words: a message, and the goal they set.
const SAID: [&str; 2] = ["queued_command", "goal_status"];

/// Tools whose result is what the user said.
const ASKS: [&str; 2] = ["AskUserQuestion", "ExitPlanMode"];

/// A larger file is read at its start and end only.
const LARGE: u64 = 1 << 20;

/// Shortens one conversation, line by line.
#[derive(Default)]
pub struct Shortener {
    /// The calls that asked the user something: their answers are kept whole.
    asked: HashSet<String>,
}

impl Shortener {
    /// The line to keep for `line` of the conversation, without its newline; `None` when nothing
    /// of it is kept.
    pub fn line(&mut self, line: &[u8]) -> Option<String> {
        if line.trim_ascii().is_empty() {
            return None;
        }
        let parsed = serde_json::from_slice::<Value>(line)
            .or_else(|_| serde_json::from_slice(&without_half_characters(line)));
        let Ok(Value::Object(mut v)) = parsed else {
            return Some(json!({"unread": String::from_utf8_lossy(line)}).to_string());
        };
        let kind = v.get("type").and_then(Value::as_str).unwrap_or_default();
        if DROPPED.iter().any(|d| kind.starts_with(d)) {
            return None;
        }
        let attached = v.get("attachment").and_then(|a| a["type"].as_str());
        if attached.is_some_and(|a| FILLER.contains(&a)) {
            return None;
        }
        // The user's words, typed while Claude was at work.
        // Or what another session told it, which counts as Claude Code's own (`isMeta`) too.
        let told = v.get("origin").is_some_and(|o| !o.is_null());
        let queued =
            told || kind == "queue-operation" || attached.is_some_and(|a| SAID.contains(&a));
        let injected = !told && v.get("isMeta") == Some(&Value::Bool(true));
        for f in REPEATED {
            v.shift_remove(f);
        }
        // The answers, with the user's notes; of other tools it repeats the result.
        let answers = v.get("toolUseResult").and_then(|r| r.get("answers"));
        let answered = answers.is_some();
        if !answered {
            v.shift_remove("toolUseResult");
        }
        for (key, value) in &mut v {
            match key.as_str() {
                "message" => self.message(value, injected),
                "toolUseResult" => shorten(value, true),
                _ => shorten(value, queued),
            }
        }
        Some(Value::Object(v).to_string())
    }

    fn message(&mut self, message: &mut Value, injected: bool) {
        let Some(m) = message.as_object_mut() else {
            return shorten(message, !injected);
        };
        for (key, value) in m {
            match value {
                Value::Array(parts) if key == "content" => {
                    for p in parts {
                        self.part(p, injected);
                    }
                }
                _ => shorten(value, key == "content" && !injected),
            }
        }
    }

    fn part(&mut self, part: &mut Value, injected: bool) {
        let Some(p) = part.as_object_mut() else {
            return shorten(part, !injected);
        };
        let kind = p.get("type").and_then(Value::as_str).unwrap_or_default();
        match kind {
            "text" => shorten(part, !injected),
            "thinking" | "redacted_thinking" => {
                p.shift_remove("signature");
                p.shift_remove("data");
            }
            "tool_use" => {
                let name = p.get("name").and_then(Value::as_str);
                let ask = name.is_some_and(|n| ASKS.contains(&n));
                if let (true, Some(id)) = (ask, p.get("id").and_then(Value::as_str)) {
                    self.asked.insert(id.to_owned());
                }
                shorten(part, true);
            }
            "tool_result" => {
                let id = p.get("tool_use_id").and_then(Value::as_str);
                let answer = id.is_some_and(|id| self.asked.contains(id));
                // An error, or why the user refused the call.
                let error = p.get("is_error") == Some(&Value::Bool(true));
                shorten(part, answer || error);
            }
            _ => shorten(part, false),
        }
    }
}

/// Take out the pictures and files in `v`, and unless `whole` the middle of long texts.
fn shorten(v: &mut Value, whole: bool) {
    match v {
        Value::String(s) if !whole && s.len() > LONG => *s = cut(s),
        Value::Array(a) => a.iter_mut().for_each(|v| shorten(v, whole)),
        Value::Object(o) => {
            drop_data(o);
            o.values_mut().for_each(|v| shorten(v, whole));
        }
        _ => {}
    }
}

/// Pictures and documents: `{"type":"base64","data":…}` and `{"base64":…}`.
fn drop_data(o: &mut Map<String, Value>) {
    if o.get("type").and_then(Value::as_str) == Some("base64") {
        o.shift_remove("data");
    }
    if o.get("base64").is_some_and(Value::is_string) {
        o.shift_remove("base64");
    }
}

/// `line` with the replacement character for each `\ud800`-`\udfff` that isn't half of a pair:
/// JavaScript writes those when it cuts a text inside an emoji, and serde_json refuses the line.
fn without_half_characters(line: &[u8]) -> Vec<u8> {
    let unit = |at: usize| {
        let hex = line.get(at..at + 6)?.strip_prefix(b"\\u")?;
        u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()
    };
    let mut out = Vec::with_capacity(line.len());
    let mut at = 0;
    while at < line.len() {
        let n = match (line[at], unit(at)) {
            (b'\\', Some(0xd800..=0xdbff)) if matches!(unit(at + 6), Some(0xdc00..=0xdfff)) => 12,
            (b'\\', Some(0xd800..=0xdfff)) => {
                out.extend_from_slice(b"\\ufffd");
                at += 6;
                continue;
            }
            // Its second character too: an escaped backslash starts no escape.
            (b'\\', _) => 2,
            _ => 1,
        };
        let end = (at + n).min(line.len());
        out.extend_from_slice(&line[at..end]);
        at = end;
    }
    out
}

/// The text of a file, cut; `None` for one that holds none (a picture).
pub fn of_file(path: &Path) -> std::io::Result<Option<String>> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    let mut start = Vec::new();
    if len <= LARGE {
        f.read_to_end(&mut start)?;
    } else {
        // Enough for END characters of any size.
        let part = 4 * END as u64;
        f.by_ref().take(part).read_to_end(&mut start)?;
    }
    let text = String::from_utf8_lossy(&start);
    // Text can hold a few of these (`find -print0`), a picture is full of them.
    let odd = |c: &char| matches!(*c, '\0' | char::REPLACEMENT_CHARACTER);
    if start.starts_with(b"%PDF") || text.chars().filter(odd).count() * 4 > text.chars().count() {
        return Ok(None);
    }
    if len <= LARGE {
        return Ok(Some(cut(&text)));
    }
    f.seek(SeekFrom::End(-4 * END as i64))?;
    let mut end = Vec::new();
    f.read_to_end(&mut end)?;
    let end = String::from_utf8_lossy(&end);
    let skip = end.chars().count().saturating_sub(END);
    Ok(Some(format!(
        "{}\n[… of {len} bytes …]\n{}",
        text.chars().take(END).collect::<String>(),
        end.chars().skip(skip).collect::<String>()
    )))
}

/// The start and the end of a long `text`.
pub fn cut(text: &str) -> String {
    let total = text.chars().count();
    if total <= LONG {
        return text.to_owned();
    }
    let byte = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(i, _)| i);
    let (start, end) = (&text[..byte(END)], &text[byte(total - END)..]);
    format!("{start}\n[… {} characters cut …]\n{end}", total - 2 * END)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(lines: &[Value]) -> Vec<Value> {
        let mut s = Shortener::default();
        lines
            .iter()
            .filter_map(|l| s.line(l.to_string().as_bytes()))
            .map(|l| serde_json::from_str(&l).unwrap())
            .collect()
    }

    fn long() -> String {
        format!("start{}end", "x y ".repeat(5_000))
    }

    #[test]
    fn what_was_written_is_kept_whole() {
        let lines = [
            json!({"type": "user", "message": {"role": "user", "content": long()}}),
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": long()}]}}),
            json!({"type": "queue-operation", "operation": "enqueue", "content": long()}),
            json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": long()}}),
            json!({"type": "attachment", "attachment": {"type": "goal_status", "condition": long()}}),
            json!({"type": "attachment", "attachment": {"type": "a_later_one", "text": "new"}}),
            json!({"type": "user", "isMeta": true, "origin": {"kind": "peer", "body": long()},
                "message": {"content": long()}}),
            json!({"type": "a-later-kind", "note": "new"}),
        ];
        assert_eq!(kept(&lines), lines);
    }

    #[test]
    fn questions_and_answers_are_kept_whole() {
        let ask = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
             "input": {"questions": [{"question": long(), "options": [{"label": "a", "description": long()}]}]}}]}});
        let answer = json!({"type": "user", "toolUseResult": {"answers": {"q": long()}},
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": long()}]}});
        assert_eq!(kept(&[ask.clone(), answer.clone()]), [ask, answer]);
    }

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let k = kept(
            &[json!({"type": "user", "toolUseResult": {"stdout": long()},
            "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": long()}]}})],
        );
        assert!(k[0].get("toolUseResult").is_none());
        let part = &k[0]["message"]["content"][0];
        let text = part["content"].as_str().unwrap();
        assert!(text.starts_with("start") && text.ends_with("end"), "{text}");
        assert!(text.contains("characters cut") && text.len() < 2_100);
    }

    #[test]
    fn calls_and_errors_are_kept_whole() {
        let lines = [
            json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "t", "name": "Agent", "input": {"prompt": long(), "body": long()}}]}}),
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t", "is_error": true, "content": long()}]}}),
        ];
        assert_eq!(kept(&lines), lines);
    }

    #[test]
    fn half_an_emoji_costs_nothing_but_itself() {
        let mut s = Shortener::default();
        let line =
            r#"{"type":"user","message":{"content":"a \ud83d b \ud83d\ude00 c:\\ud83d TEXT"}}"#;
        let line = line.replace("TEXT", &long().replace('\n', " "));
        let v: Value = serde_json::from_str(&s.line(line.as_bytes()).unwrap()).unwrap();
        let text = v["message"]["content"].as_str().unwrap();
        assert!(
            text.starts_with("a \u{fffd} b 😀 c:\\ud83d start"),
            "{}",
            &text[..40]
        );
        assert!(text.ends_with(&long()));
    }

    #[test]
    fn files_give_their_text_and_pictures_none() {
        let dir = tempfile::tempdir().unwrap();
        let of = |bytes: &[u8]| {
            let p = dir.path().join("f");
            std::fs::write(&p, bytes).unwrap();
            of_file(&p).unwrap()
        };
        assert_eq!(of(b"all ok \xff ok").unwrap(), "all ok \u{fffd} ok");
        assert_eq!(of(b"src/a.rs\0src/b.rs\0").unwrap(), "src/a.rs\0src/b.rs\0");
        assert_eq!(of(b"\x89PNG\0\0"), None);
        let large = format!("start{}end", "x".repeat(2 << 20));
        let t = of(large.as_bytes()).unwrap();
        assert!(t.starts_with("start") && t.ends_with("end") && t.len() < 2_100);
    }

    #[test]
    fn pictures_signatures_and_the_api_log_go() {
        let picture = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}});
        let k = kept(&[
            json!({"type": "api-request-blob", "x": 1}),
            json!({"type": "api-request", "x": 1}),
            json!({"type": "file-history-snapshot"}),
            json!({"type": "attachment", "attachment": {"type": "skill_listing", "content": "x"}}),
            json!({"type": "user", "message": {"content": [picture, {"type": "tool_result", "tool_use_id": "t", "content": [picture]}]}}),
            json!({"type": "assistant", "message": {"content": [{"type": "thinking", "thinking": "hm", "signature": "zzz"}]}}),
        ]);
        assert_eq!(k.len(), 2);
        let all = serde_json::to_string(&k).unwrap();
        assert!(!all.contains("QUJD") && !all.contains("zzz"), "{all}");
        assert!(all.contains("image/png") && all.contains("hm"), "{all}");
    }

    #[test]
    fn a_line_that_is_no_record_is_kept_and_text_is_cut_between_characters() {
        let mut s = Shortener::default();
        let whole = format!("half a li{}", long());
        let kept: Value = serde_json::from_str(&s.line(whole.as_bytes()).unwrap()).unwrap();
        assert_eq!(kept["unread"], whole);
        assert_eq!(s.line(b"  "), None);
        assert!(cut(&"é".repeat(3_000)).contains("[… 1000 characters cut …]"));
    }
}
