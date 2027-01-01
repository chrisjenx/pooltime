//! A session's last message, and what came in after it, by the end of its transcript.
//!
//! Claude Code writes a message as a row for each of its parts. The message here is all the texts of
//! it, with a blank line between two, and its id is the `uuid` of the row with the last one. What a view
//! is shown ([`Peek`](pooltime_plugin::Peek)'s `last`) and what an answer is held against
//! ([`super::say`]) are both read by [`end_of`].

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use super::chain;
use super::peek::{read_tail, written_at, MAX_TEXT, TAIL_BYTES};

/// Rows of Claude Code's own after a turn, by their `subtype`. Any other `system` row may be something
/// that the session was told (a slash command's output, a schedule).
const AFTER_A_TURN: [&str; 3] = ["turn_duration", "stop_hook_summary", "away_summary"];

/// Attachments with somebody's words.
const SAID: [&str; 2] = ["queued_command", "goal_status"];

/// A session's last message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Last {
    pub id: String,
    /// All of it, unmasked.
    pub text: String,
    /// When it was written (Unix ms).
    pub at: Option<u64>,
    /// Something came after it, or waits to: words of anybody, or the session went on by itself. Also
    /// where that can't be told.
    pub over: bool,
}

/// The last message in the transcript's end `text`, by the rows whose uuid `keep` accepts. `None` when
/// there is none, or not all of it is there.
pub fn end_of(text: &str, mut keep: impl FnMut(&str) -> bool) -> Option<Last> {
    let mut over = waits(text);
    let mut lines = text.lines().rev().filter(|l| !l.trim().is_empty());
    let (id, at, message, mut texts) = loop {
        let Ok(row) = serde_json::from_str::<Value>(lines.next()?) else {
            // It may be being written.
            over = true;
            continue;
        };
        if !counts(&row, &mut keep) {
            continue;
        }
        let texts = texts_of(&row);
        if texts.is_empty() {
            over |= comes_in(&row);
            continue;
        }
        let parts = row.pointer("/message/content").and_then(Value::as_array);
        over |= parts
            .and_then(|p| p.last())
            .is_some_and(|p| p["type"] != "text");
        let of = |at: &str| row.pointer(at).and_then(Value::as_str).unwrap_or_default();
        let message = of("/message/id").to_owned();
        break (of("/uuid").to_owned(), written_at(&row), message, texts);
    };
    // The parts of it that were written before.
    let mut whole = message.is_empty();
    while !whole {
        let Some(line) = lines.next() else {
            // All there is, or cut off.
            whole = (text.len() as u64) < TAIL_BYTES;
            break;
        };
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            if line.contains(&message) {
                return None;
            }
            continue;
        };
        if !counts(&row, &mut keep) {
            continue;
        }
        let kind = row["type"].as_str().unwrap_or_default();
        let its = row.pointer("/message/id").and_then(Value::as_str) == Some(&message);
        match kind {
            "assistant" if its => {
                let mut before = texts_of(&row);
                before.append(&mut texts);
                texts = before;
            }
            "assistant" => whole = true,
            "user" => whole = !is_result(&row),
            _ => {}
        }
    }
    let text = texts.join("\n\n");
    let fits = whole && !id.is_empty() && text.chars().count() <= MAX_TEXT;
    fits.then_some(Last { id, text, at, over })
}

/// Whether a row is of the conversation itself.
fn counts(row: &Value, keep: &mut impl FnMut(&str) -> bool) -> bool {
    row["isSidechain"] != true && row["uuid"].as_str().is_none_or(keep)
}

/// The texts of an assistant's row.
fn texts_of(row: &Value) -> Vec<String> {
    let parts = row.pointer("/message/content").and_then(Value::as_array);
    let its = parts.filter(|_| row["type"] == "assistant");
    let texts = its.into_iter().flatten().filter(|p| p["type"] == "text");
    let texts = texts.filter_map(|p| Some(p["text"].as_str()?.trim()));
    texts.filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

fn is_result(row: &Value) -> bool {
    let parts = row.pointer("/message/content").and_then(Value::as_array);
    parts.is_some_and(|p| p.iter().any(|p| p["type"] == "tool_result"))
}

/// Whether a row says that something reached the session or that it went on. In doubt, yes: only what
/// Claude Code notes for itself has no uuid.
fn comes_in(row: &Value) -> bool {
    let of = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    match &*of(&row["type"]) {
        "queue-operation" => true,
        "system" => !AFTER_A_TURN.contains(&&*of(&row["subtype"])),
        "attachment" => {
            let a = &row["attachment"];
            SAID.contains(&&*of(&a["type"])) || !a["origin"].is_null() || !a["prompt"].is_null()
        }
        "progress" => false,
        _ => row["uuid"].is_string(),
    }
}

/// Whether something that was put in the session's queue is still in it.
fn waits(text: &str) -> bool {
    let mut waiting = 0_usize;
    for line in text.lines().filter(|l| l.contains("\"queue-operation\"")) {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row["type"] != "queue-operation" {
            continue;
        }
        waiting = match row["operation"].as_str() {
            Some("enqueue") => waiting + 1,
            Some("popAll") => 0,
            _ => waiting.saturating_sub(1),
        };
    }
    waiting > 0
}

/// [`end_of`] the live conversation in the transcript at `path`. Fails where that can't be told.
pub(in crate::fleet) fn read(path: &Path) -> std::io::Result<Option<Last>> {
    // First: what is written after this counts as live.
    let live = chain::open(path)?;
    let text = read_tail(path).ok_or_else(|| std::io::Error::other("can't be read"))?;
    let last = end_of(&text, |uuid| live.get().shows(uuid));
    Ok(last)
}

/// When a message that `is` the one looked for came in after the row `id` of the transcript at `path`,
/// as a person's: now where the row doesn't say when. Also one on a branch that was rewound since. Fails
/// where that can't be told, such as in a transcript without that row.
pub(super) fn heard(
    path: &Path,
    id: &str,
    is: impl Fn(&str) -> bool,
) -> std::io::Result<Option<u64>> {
    let from = chain::open(path)?.get().node(chain::id_of(id)).copied();
    let from = from.ok_or_else(|| std::io::Error::other("it is not in the transcript"))?;
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(from.offset))?;
    let mut rows = Vec::new();
    f.read_to_end(&mut rows)?;
    let rows = String::from_utf8_lossy(&rows);
    for line in rows.lines().skip(1) {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let theirs = |origin: &Value| origin["kind"].as_str().is_none_or(|k| k == "human");
        let said = match row["type"].as_str() {
            Some("queue-operation") if row["operation"] == "enqueue" => &row["content"],
            Some("attachment") if theirs(&row["attachment"]["origin"]) => {
                &row["attachment"]["prompt"]
            }
            Some("user") if theirs(&row["origin"]) && row["isSidechain"] != true => {
                &row["message"]["content"]
            }
            _ => continue,
        };
        if is(&super::arrived::said(said)) {
            return Ok(Some(written_at(&row).unwrap_or_else(crate::util::now_ms)));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::super::chain::sample as b;
    use super::*;
    use serde_json::json;

    fn end(rows: &[Value]) -> Option<Last> {
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        end_of(&text, |_| true)
    }

    fn asked() -> Vec<Value> {
        vec![
            b::prompt(1, None, "Look at #12"),
            b::text(2, 1, "m1", "I look."),
            b::tool_use(3, 2, "m1", "t1"),
            b::tool_result(4, 3, "t1"),
            b::text(5, 4, "m2", "It is fine.\n\nShall I merge #12?"),
        ]
    }

    fn queue(operation: &str) -> Value {
        json!({"type": "queue-operation", "operation": operation, "content": "x"})
    }

    #[test]
    fn the_last_message_is_whole_and_known_by_its_last_text() {
        let last = end(&asked()).unwrap();
        assert_eq!(last.id, b::u(5));
        assert_eq!(last.text, "It is fine.\n\nShall I merge #12?");
        assert!(last.at.is_some() && !last.over);
        // One with several texts, and a call between them.
        let mut rows = asked();
        rows.extend([
            b::prompt(6, Some(5), "Go on"),
            b::text(7, 6, "m3", "First this."),
            b::tool_use(8, 7, "m3", "t2"),
            b::tool_result(9, 8, "t2"),
            b::text(10, 9, "m3", "And that?"),
        ]);
        let last = end(&rows).unwrap();
        assert_eq!(
            (last.id, &*last.text, last.over),
            (b::u(10), "First this.\n\nAnd that?", false)
        );
        // The same id in an earlier turn is another message.
        rows[4]["message"]["id"] = json!("m3");
        assert_eq!(end(&rows).unwrap().text, "First this.\n\nAnd that?");
    }

    #[test]
    fn one_that_is_not_all_there_is_unknown() {
        assert_eq!(end(&[]), None);
        assert_eq!(end(&[b::prompt(1, None, "Hi")]), None);
        assert_eq!(end(&[b::text(1, 0, "m1", &"a".repeat(MAX_TEXT + 1))]), None);
        let mut rows = asked();
        rows[4].as_object_mut().unwrap().remove("uuid");
        assert_eq!(end(&rows), None);
        // A part of it can't be read.
        let text = format!(
            "{{\"id\":\"m2\",\n{}\n",
            b::text(5, 4, "m2", "Shall I merge #12?")
        );
        assert_eq!(end_of(&text, |_| true), None);
    }

    #[test]
    fn what_claude_code_notes_after_a_turn_is_nothing_that_came_in() {
        let mut rows = asked();
        rows.splice(1..1, [queue("enqueue"), queue("remove")]);
        rows.extend([
            b::system(6, 5, "turn_duration"),
            b::system(7, 6, "stop_hook_summary"),
            b::attachment(8, 7),
            json!({"type": "last-prompt", "lastPrompt": "x"}),
            json!({"type": "file-history-snapshot"}),
        ]);
        assert!(!end(&rows).unwrap().over);
        // A subagent's, and a branch that was rewound.
        let mut other = b::prompt(9, Some(8), "x");
        other["isSidechain"] = json!(true);
        rows.push(other);
        rows.push(b::prompt(10, Some(8), "x"));
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        assert!(!end_of(&text, |u| u != b::u(10)).unwrap().over);
        assert!(end_of(&text, |_| true).unwrap().over);
    }

    #[test]
    fn anything_that_came_in_is_after_it() {
        let mut others = b::prompt(6, Some(5), "x");
        others["origin"] = json!({"kind": "peer"});
        let mut meta = others.clone();
        meta["isMeta"] = json!(true);
        let said = json!({"type": "queued_command", "prompt": "x"});
        let mut queued = b::attachment(6, 5);
        queued["attachment"] = said;
        for row in [
            b::prompt(6, Some(5), "Go on"),
            others,
            meta,
            queue("enqueue"),
            queue("dequeue"),
            queued,
            b::system(6, 5, "local_command"),
            b::system(6, 5, "scheduled_task_fire"),
            b::tool_use(6, 5, "m2", "t2"),
            b::tool_result(6, 5, "t1"),
            json!({"type": "something new", "uuid": b::u(6)}),
        ] {
            let mut rows = asked();
            rows.push(row.clone());
            // And what Claude Code notes after it.
            rows.push(b::system(7, 6, "turn_duration"));
            let last = end(&rows).unwrap();
            assert!(last.over && last.id == b::u(5), "{row}");
        }
        // One that is being written, or that waits since before the message.
        let text: String = asked().iter().map(|r| format!("{r}\n")).collect();
        assert!(
            end_of(&format!("{text}{{\"type\":\"us"), |_| true)
                .unwrap()
                .over
        );
        let mut rows = asked();
        rows.splice(1..1, [queue("enqueue")]);
        assert!(end(&rows).unwrap().over);
    }

    #[test]
    fn a_message_is_heard_after_the_row_it_answers_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let heard = |rows: &[Value]| {
            let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
            std::fs::write(&path, text).unwrap();
            super::heard(&path, &b::u(5), |t| t == "Yes")
        };
        let mut rows = asked();
        rows[0]["message"]["content"] = json!("Yes");
        assert_eq!(heard(&rows).unwrap(), None, "before it");
        for row in [
            b::prompt(6, Some(5), "Yes"),
            json!({"type": "queue-operation", "operation": "enqueue", "content": "Yes"}),
            json!({"type": "attachment", "uuid": b::u(6), "parentUuid": b::u(5),
                   "attachment": {"type": "queued_command", "prompt": "Yes"}}),
        ] {
            rows.push(row.clone());
            assert!(heard(&rows).unwrap().is_some(), "{row}");
            // On a branch that was rewound since.
            rows.push(b::prompt(7, Some(4), "Something else"));
            assert!(heard(&rows).unwrap().is_some(), "{row}");
            rows.truncate(5);
        }
        let mut others = b::prompt(6, Some(5), "Yes");
        others["origin"] = json!({"kind": "peer"});
        rows.push(others);
        assert_eq!(heard(&rows).unwrap(), None);
        assert!(heard(&rows[..3]).is_err(), "nobody can tell");
    }
}
