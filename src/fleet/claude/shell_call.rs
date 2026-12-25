//! The Bash call that started a background shell, found in a session's transcripts by the shell's
//! id: `fan` in `state.json` has only the start of the command.
//!
//! Transcripts reach hundreds of megabytes and a session can have thousands of subagents, so a
//! file is searched by time for where the shell started, and only what was written around then is
//! read.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;

use super::transcript::{subagent_dir, written_at};

/// How far from the shell's start its call and its result may stand: a command may wait for a
/// permission first, and one moved to the background does so once its time (ten minutes) is up.
const AROUND_MS: u64 = 15 * 60_000;
/// The search by time ends at a stretch this long.
const STEP: u64 = 1 << 20;
/// The most read for one shell, over all files.
const MAX_READ: u64 = 256 << 20;
/// How deep below the `subagents` folder transcripts are looked for (a workflow's lie deeper).
const MAX_DEPTH: usize = 4;

/// What a session asked Bash to run.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub command: String,
    pub description: Option<String>,
}

/// The call that started shell `id` at `started_at` (Unix ms), in the session's `transcript` or
/// one of its subagents'. `None` when it isn't there.
pub fn find(transcript: &Path, id: &str, started_at: u64) -> Option<Call> {
    let mut left = MAX_READ;
    look_in(transcript, id, started_at, &mut left).or_else(|| {
        let mut files = Vec::new();
        written_since(&subagent_dir(transcript), started_at, MAX_DEPTH, &mut files);
        files
            .iter()
            .find_map(|f| look_in(f, id, started_at, &mut left))
    })
}

/// The transcripts in `dir` and below that were written to at `since` or later.
fn written_since(dir: &Path, since: u64, depth: usize, found: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, Ok(kind)) = (e.path(), e.file_type()) else {
            continue;
        };
        if kind.is_dir() && depth > 0 {
            written_since(&path, since, depth - 1, found);
        } else if kind.is_file() && path.extension().is_some_and(|x| x == "jsonl") {
            let at = e.metadata().and_then(|m| m.modified());
            if at.is_ok_and(|at| at >= UNIX_EPOCH + Duration::from_millis(since)) {
                found.push(path);
            }
        }
    }
}

/// [`find`] in one file, reading at most `left` bytes, which it counts down.
fn look_in(path: &Path, id: &str, started_at: u64, left: &mut u64) -> Option<Call> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut from = 0;
    let mut to = file.metadata().ok()?.len();
    let first = started_at.saturating_sub(AROUND_MS);
    let last = started_at.saturating_add(AROUND_MS);
    while to - from > STEP {
        let middle = from + (to - from) / 2;
        match first_time_after(&mut file, middle, left) {
            Some(at) if at < first => from = middle,
            _ => to = middle,
        }
    }
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut reader = BufReader::new(file);
    if from > 0 {
        next_line(&mut reader, left)?;
    }
    let mut calls = HashMap::new();
    while let Some(line) = next_line(&mut reader, left) {
        if written_at(&line).is_some_and(|at| at > last) {
            break;
        }
        let has = |part: &str| memchr::memmem::find(&line, part.as_bytes()).is_some();
        let (call, result) = (has("\"Bash\""), has("\"tool_result\"") && has(id));
        if !call && !result {
            continue;
        }
        let Ok(row) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let blocks = row.pointer("/message/content").and_then(Value::as_array);
        for b in blocks.into_iter().flatten() {
            let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
            match b.get("type").and_then(Value::as_str) {
                Some("tool_use") if text(b, "name").as_deref() == Some("Bash") => {
                    let input = &b["input"];
                    if let (Some(use_id), Some(command)) = (text(b, "id"), text(input, "command")) {
                        let description = text(input, "description");
                        calls.insert(
                            use_id,
                            Call {
                                command,
                                description,
                            },
                        );
                    }
                }
                Some("tool_result") if started(b, id) => {
                    if let Some(call) = text(b, "tool_use_id").and_then(|u| calls.remove(&u)) {
                        return Some(call);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Whether a tool's result says that its command runs in the background as `id`: `Command
/// running in background with ID: <id>. …`, or `Command … was moved to the background (ID: <id>)`.
fn started(result: &Value, id: &str) -> bool {
    let content = result.get("content");
    let text = content
        .and_then(Value::as_str)
        .or_else(|| content?.pointer("/0/text")?.as_str())
        .unwrap_or_default();
    let named = text.split_once("ID: ").and_then(|(before, rest)| {
        let rest = rest.strip_prefix(id)?;
        Some(before.contains("background") && !rest.starts_with(|c: char| c.is_alphanumeric()))
    });
    text.starts_with("Command ") && named == Some(true)
}

/// When the first row that says so was written, of those that start after byte `at`.
fn first_time_after(file: &mut std::fs::File, at: u64, left: &mut u64) -> Option<u64> {
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut reader = BufReader::new(file);
    next_line(&mut reader, left)?;
    std::iter::from_fn(|| next_line(&mut reader, left)).find_map(|line| written_at(&line))
}

/// The next whole line; `None` at the end, or once nothing is `left` to read.
fn next_line(reader: &mut impl BufRead, left: &mut u64) -> Option<Vec<u8>> {
    let mut line = Vec::new();
    let n = reader.take(*left).read_until(b'\n', &mut line).ok()?;
    *left -= n as u64;
    (line.last() == Some(&b'\n')).then_some(line)
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::{json, Value};

    use super::*;

    const T0: u64 = 1_700_000_000_000;

    fn iso(ms: u64) -> String {
        time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
            .unwrap()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    }

    /// A Bash call made at `ms`.
    pub(crate) fn call(ms: u64, use_id: &str, command: &str, description: &str) -> Value {
        json!({"type": "assistant", "timestamp": iso(ms), "message": {"content": [
            {"type": "tool_use", "id": use_id, "name": "Bash", "input": {
                "command": command, "description": description, "run_in_background": true}}]}})
    }

    /// Its result at `ms`: it runs as shell `id`.
    pub(crate) fn started(ms: u64, use_id: &str, id: &str) -> Value {
        let text = format!("Command running in background with ID: {id}. Output is being written");
        result(ms, use_id, &text)
    }

    fn result(ms: u64, use_id: &str, text: &str) -> Value {
        json!({"type": "user", "timestamp": iso(ms), "message": {"content": [
            {"type": "tool_result", "tool_use_id": use_id, "content": text}]}})
    }

    pub(crate) fn write(path: &Path, rows: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(path, text).unwrap();
    }

    fn command(path: &Path, id: &str, at: u64) -> Option<String> {
        find(path, id, at).map(|c| c.command)
    }

    #[test]
    fn the_call_is_the_one_whose_result_names_the_shell() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("s1.jsonl");
        write(
            &main,
            &[
                call(T0, "u1", "./one.sh", "First"),
                call(T0 + 10, "u2", "./two.sh", "Second"),
                started(T0 + 20, "u2", "b2"),
                started(T0 + 30, "u1", "b1"),
                // Another command's output that quotes such a line starts nothing.
                call(T0 + 40, "u3", "cat log", "Read the log"),
                result(
                    T0 + 50,
                    "u3",
                    "log: Command running in background with ID: b9.",
                ),
                call(T0 + 60, "u4", "./slow.sh", "Slow"),
                result(
                    T0 + 600_000,
                    "u4",
                    "Command did not complete within its 600s timeout and was moved to the \
                     background (ID: b4). Output is being written to: /x",
                ),
            ],
        );
        let first = Call {
            command: "./one.sh".into(),
            description: Some("First".into()),
        };
        assert_eq!(find(&main, "b1", T0 + 5), Some(first));
        assert_eq!(command(&main, "b2", T0 + 15).as_deref(), Some("./two.sh"));
        assert_eq!(command(&main, "b4", T0 + 65).as_deref(), Some("./slow.sh"));
        assert_eq!(command(&main, "b9", T0 + 45), None);
        assert_eq!(command(&main, "b", T0 + 5), None, "part of an id");
        assert_eq!(command(&dir.path().join("none.jsonl"), "b1", T0), None);
        // An odd start is no harm.
        assert_eq!(command(&main, "gone", u64::MAX), None);
    }

    #[test]
    fn a_subagents_call_is_found_however_deep_its_transcript_lies() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("s1.jsonl");
        write(&main, &[call(T0, "u1", "./one.sh", "First")]);
        let sub = dir.path().join("s1/subagents");
        let rows = |id: &str, sh: &str| [call(T0, "u7", sh, "Sub"), started(T0 + 9, "u7", id)];
        write(&sub.join("agent-a1.jsonl"), &rows("b7", "./sub.sh"));
        write(
            &sub.join("workflows/w1/agent-a2.jsonl"),
            &rows("b8", "./deep.sh"),
        );
        assert_eq!(command(&main, "b7", T0 + 5).as_deref(), Some("./sub.sh"));
        assert_eq!(command(&main, "b8", T0 + 5).as_deref(), Some("./deep.sh"));
    }

    /// Found by its time, wherever it stands in a transcript larger than one step of the search.
    #[test]
    fn a_call_is_found_by_its_time_in_a_long_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("s1.jsonl");
        let pad = "x".repeat(20_000);
        const HOUR: u64 = 3_600_000;
        let mut rows = Vec::new();
        for n in 0..400 {
            let at = T0 + n * HOUR;
            rows.push(call(at, &format!("u{n}"), &format!("./n{n}.sh"), "N"));
            rows.push(started(at + 10, &format!("u{n}"), &format!("b{n}x")));
            // Rows without a time are there too.
            rows.push(json!({"type": "summary", "text": pad}));
        }
        write(&main, &rows);
        for n in [0, 1, 199, 398, 399] {
            let found = command(&main, &format!("b{n}x"), T0 + n * HOUR + 5);
            assert_eq!(found, Some(format!("./n{n}.sh")), "{n}");
        }
        // Not where its time says: the rest of the file isn't read for it.
        assert_eq!(command(&main, "b300x", T0), None);
    }
}
