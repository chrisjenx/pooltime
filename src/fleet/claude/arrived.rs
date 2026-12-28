//! Whether words sent to a session got there, by what Claude Code wrote since: for a reply whose
//! delivery nobody heard the end of, before it is sent again.
//!
//! A message sent to a session is an `enqueue` row at once, whether or not a turn runs, and later
//! the user's message or a `queued_command`. One that answered a dialog is in that call's result
//! alone, and one for a session that did not run waits in its job's `state.json`.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use super::state::parse_iso_ms;
use super::ClaudeCli;

/// Read first of a transcript's end; more when that doesn't reach back far enough.
const FIRST_READ: u64 = 2_000_000;
/// A row this close to when another reply had arrived is that one's.
const OTHERS: u64 = 1_500;
/// The calls whose result can be the owner's words.
const DIALOGS: [&str; 2] = [crate::fleet::dialog::TOOL, "ExitPlanMode"];

impl ClaudeCli {
    /// When `text` got to the session, at `since` (Unix ms) or later; now when it is queued for
    /// it. `others`: when other replies did, which it is not.
    pub async fn arrived(
        &self,
        session_id: &str,
        text: &str,
        since: u64,
        others: Vec<u64>,
    ) -> Result<Option<u64>> {
        let (dir, sid, text) = (
            self.resolved_config_dir(),
            session_id.to_owned(),
            text.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            let job = super::peek::job_for_session(&dir, &sid);
            let state = job.and_then(|j| super::peek::read_state(&dir, &j));
            let queued = state.as_ref().and_then(|s| s.get("queuedPrompt")?.as_str());
            if queued.is_some_and(|q| Words::of(&text).within(q)) {
                return Ok(Some(crate::util::now_ms()));
            }
            match super::peek::transcript_path(&dir, &sid, state.as_ref()) {
                Some(path) => Ok(in_transcript(
                    &end_from(&path, since)?,
                    &text,
                    since,
                    &others,
                )),
                // A session that never ran has none.
                None => Ok(None),
            }
        })
        .await?
    }
}

/// The end of the transcript at `path`, from before `since` on (or all of it).
fn end_from(path: &Path, since: u64) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let len = f.seek(SeekFrom::End(0))?;
    let mut want = FIRST_READ;
    loop {
        f.seek(SeekFrom::Start(len.saturating_sub(want)))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        let first = text.lines().find_map(written);
        if want >= len || first.is_some_and(|at| at < since) {
            return Ok(text);
        }
        want *= 4;
    }
}

fn written(line: &str) -> Option<u64> {
    let row: Value = serde_json::from_str(line).ok()?;
    parse_iso_ms(row.get("timestamp")?.as_str()?)
}

fn in_transcript(rows: &str, text: &str, since: u64, others: &[u64]) -> Option<u64> {
    let want = Words::of(text);
    let mut dialogs: HashSet<String> = HashSet::new();
    // Those queued, and those that a turn took: the same ones again, or some that never queued.
    let mut queued = false;
    let (mut mine, mut taken): (Option<u64>, Option<u64>) = (None, None);
    for line in rows.lines() {
        let may_be = [
            "\"enqueue\"",
            "\"queued_command\"",
            "\"user\"",
            DIALOGS[0],
            DIALOGS[1],
        ];
        if !may_be.iter().any(|w| line.contains(w)) {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let of = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default();
        let content = row.pointer("/message/content");
        let parts = || content.and_then(Value::as_array).into_iter().flatten();
        if of("type") == "assistant" {
            for c in parts() {
                let is = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or_default();
                if is("type") == "tool_use" && DIALOGS.contains(&is("name")) {
                    dialogs.insert(is("id").to_owned());
                }
            }
            continue;
        }
        let Some(at) = parse_iso_ms(of("timestamp")).filter(|at| *at >= since) else {
            continue;
        };
        let another = others.iter().any(|o| o.abs_diff(at) <= OTHERS);
        let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
        match of("type") {
            "queue-operation" if of("operation") == "enqueue" && want.are(of("content")) => {
                queued = true;
                mine = mine.or((!another).then_some(at));
            }
            "attachment" => {
                let att = &row["attachment"];
                if att["type"] == "queued_command" && theirs(&att["origin"]) {
                    let is = !another && want.are(&said(&att["prompt"]));
                    taken = taken.or(is.then_some(at));
                }
            }
            "user" if !flag("isMeta") && !flag("isSidechain") => {
                let result = parts().find(|c| c["type"] == "tool_result");
                if let Some(r) = result {
                    let id = r["tool_use_id"].as_str().unwrap_or_default();
                    if dialogs.contains(id) && !another && want.answered(&row, r) {
                        return Some(at);
                    }
                } else if theirs(&row["origin"]) {
                    // Those queued for a session that did not run are one message.
                    let said = content.map(said).unwrap_or_default();
                    let is = !another && (want.within(&said) || want.ran(&said));
                    taken = taken.or(is.then_some(at));
                }
            }
            _ => {}
        }
    }
    mine.or(taken.filter(|_| !queued))
}

/// Whether a message is a person's: Claude Code says so, or says nothing.
fn theirs(origin: &Value) -> bool {
    let kind = origin.get("kind").and_then(Value::as_str);
    kind.is_none_or(|k| k == "human")
}

/// The text of a message's content, or of its blocks.
fn said(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let texts = parts.iter().filter_map(|p| p.get("text")?.as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// A message as it is compared: its lines with their spacing evened out, without the tags of its
/// images (each delivery saves them under other names).
struct Words {
    lines: Vec<String>,
}

impl Words {
    fn of(text: &str) -> Words {
        let mut bare = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("[Image") {
            let tag = &rest[start..];
            bare.push_str(&rest[..start]);
            let is = tag.starts_with("[Image #") || tag.starts_with("[Image: source: ");
            match tag.find(']').filter(|_| is) {
                Some(end) => rest = &tag[end + 1..],
                None => {
                    bare.push_str("[Image");
                    rest = &tag["[Image".len()..];
                }
            }
        }
        bare.push_str(rest);
        let even = |l: &str| l.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines = bare.lines().map(even).filter(|l| !l.is_empty());
        Words {
            lines: lines.collect(),
        }
    }

    fn are(&self, text: &str) -> bool {
        self.lines == Words::of(text).lines && (!self.lines.is_empty() || text.contains("[Image"))
    }

    /// Whether they are `text`, or whole lines of it, one after the other.
    fn within(&self, text: &str) -> bool {
        let n = self.lines.len();
        self.are(text) || (n > 0 && Words::of(text).lines.windows(n).any(|w| w == self.lines))
    }

    /// Whether `text` is the row of the slash command they are.
    fn ran(&self, text: &str) -> bool {
        let tag = |name: &str| {
            let (_, rest) = text.split_once(&format!("<{name}>"))?;
            Some(rest.split_once(&format!("</{name}>"))?.0.trim())
        };
        let Some(name) = tag("command-name") else {
            return false;
        };
        let args = tag("command-args").unwrap_or_default();
        self.are(format!("{name} {args}").trim())
    }

    /// Whether they are what the dialog with this `result` was answered.
    fn answered(&self, row: &Value, result: &Value) -> bool {
        // An answer to a question that takes several is written with its parts in quotes.
        let bare = |t: &str| -> String {
            let lines = Words::of(t).lines.concat();
            lines.chars().filter(|c| c.is_alphanumeric()).collect()
        };
        let mine = bare(&self.lines.join("\n"));
        if mine.is_empty() {
            return false;
        }
        match row
            .pointer("/toolUseResult/answers")
            .and_then(Value::as_object)
        {
            Some(a) => (a.values().filter_map(Value::as_str)).any(|a| bare(a) == mine),
            None => bare(&said(&result["content"])).contains(&mine),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const T0: u64 = 1_796_119_260_000;

    fn at(ms: u64) -> String {
        let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(T0 + ms) * 1_000_000);
        let fmt = &time::format_description::well_known::Rfc3339;
        t.unwrap().format(fmt).unwrap()
    }

    fn queued(ms: u64, text: &str) -> Value {
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": at(ms), "content": text})
    }

    fn typed(ms: u64, text: &str) -> Value {
        json!({"type": "user", "timestamp": at(ms), "origin": {"kind": "human"},
               "message": {"role": "user", "content": text}})
    }

    fn found(rows: &[Value], text: &str, others: &[u64]) -> bool {
        let rows: String = rows.iter().map(|r| format!("{r}\n")).collect();
        in_transcript(&rows, text, T0, others).is_some()
    }

    #[test]
    fn a_message_is_found_wherever_it_went() {
        let taken = json!({"type": "attachment", "timestamp": at(5), "attachment": {
            "type": "queued_command", "prompt": "Paint it  blue", "origin": {"kind": "human"}}});
        let blocks = json!({"type": "user", "timestamp": at(5),
            "message": {"content": [{"type": "text", "text": "Paint it blue"}]}});
        for row in [
            queued(5, "Paint it blue\n"),
            typed(5, "Paint it blue"),
            taken,
            blocks,
        ] {
            assert!(
                found(std::slice::from_ref(&row), "Paint it blue", &[]),
                "{row}"
            );
            assert!(!found(&[row], "Paint it red", &[]));
        }
        // Not before it was sent, nor what others said.
        let peer = json!({"type": "user", "timestamp": at(5), "origin": {"kind": "peer"},
            "message": {"content": "Paint it blue"}});
        let meta = json!({"type": "user", "timestamp": at(5), "isMeta": true,
            "message": {"content": "Paint it blue"}});
        let output = json!({"type": "user", "timestamp": at(5), "message": {"content": [
            {"type": "tool_result", "tool_use_id": "b1", "content": "Paint it blue"}]}});
        let mut before = typed(0, "Paint it blue");
        before["timestamp"] = json!("2026-11-30T00:00:00.000Z");
        for row in [peer, meta, output, before] {
            assert!(
                !found(std::slice::from_ref(&row), "Paint it blue", &[]),
                "{row}"
            );
        }
    }

    #[test]
    fn images_commands_and_joined_messages_are_told() {
        let sent = "[Image #1] like this? [Image: source: /t/aa-1.png]";
        let there = "[Image #1] like this? [Image: source: /t/bb-1.png]";
        assert!(found(&[queued(5, there)], sent, &[]));
        // An image alone.
        assert!(found(
            &[queued(5, "[Image: source: /t/b.png]")],
            "[Image: source: /t/a.png]",
            &[]
        ));
        assert!(!found(&[queued(5, "")], "[Image: source: /t/a.png]", &[]));
        let ran =
            "<command-name>/compact</command-name>\n<command-args>keep the plan</command-args>";
        assert!(found(&[typed(5, ran)], "/compact keep the plan", &[]));
        assert!(!found(&[typed(5, ran)], "/compact", &[]));
        // Two that waited for a session that did not run.
        let both = "First this.\nThen\nthat.";
        assert!(found(&[typed(5, both)], "Then\nthat.", &[]));
        assert!(!found(&[typed(5, both)], "that", &[]));
    }

    #[test]
    fn an_answered_dialog_has_the_words() {
        let ask = json!({"type": "assistant", "timestamp": at(0), "message": {"content": [
            {"type": "tool_use", "id": "t1", "name": "AskUserQuestion", "input": {}}]}});
        let end = |answer: &str| {
            json!({"type": "user", "timestamp": at(9), "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "Answered."}]},
                "toolUseResult": {"answers": {"Which fruits?": answer}}})
        };
        assert!(found(&[ask.clone(), end("Plum")], "Plum", &[]));
        assert!(found(
            &[ask.clone(), end("Plum, \"mango, ripe\"")],
            "Plum, mango, ripe",
            &[]
        ));
        assert!(!found(&[ask.clone(), end("Apple")], "Plum", &[]));
        let plan = json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "id": "p1", "name": "ExitPlanMode", "input": {}}]}});
        let no = json!({"type": "user", "timestamp": at(9), "message": {"content": [
            {"type": "tool_result", "tool_use_id": "p1", "content": "Rejected: smaller steps"}]}});
        assert!(found(&[plan, no], "smaller steps", &[]));
    }

    /// The same words under another id are another message, also once a turn takes them.
    #[test]
    fn the_same_words_of_another_reply_do_not_count() {
        let rows = [queued(5_000, "yes"), typed(60_000, "yes")];
        assert!(found(&rows, "yes", &[]));
        assert!(!found(&rows, "yes", &[T0 + 5_100]));
        let both = [queued(5_000, "yes"), queued(9_000, "yes")];
        assert!(found(&both, "yes", &[T0 + 5_100]));
    }

    #[test]
    fn a_long_transcript_is_read_back_far_enough() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("t.jsonl");
        let filler =
            json!({"type": "assistant", "timestamp": at(9_000), "text": "x".repeat(1_000)});
        let mut all = format!("{}\n{}\n", typed(0, "Start"), queued(5_000, "yes"));
        for _ in 0..5_000 {
            all.push_str(&format!("{filler}\n"));
        }
        std::fs::write(&path, all).unwrap();
        let end = end_from(&path, T0 + 1_000).unwrap();
        assert_eq!(
            in_transcript(&end, "yes", T0 + 1_000, &[]),
            Some(T0 + 5_000)
        );
        let end = end_from(&path, T0 + 10_000).unwrap();
        assert!(end.len() < 3_000_000, "no more than needed");
    }
}
