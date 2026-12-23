//! Whether the owner's words a judge quotes are there: in the last message the owner typed in
//! this session. The judge's own claim that it found them is never taken.

use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::fleet::ask;
use crate::fleet::claude::state::parse_iso_ms;
use crate::fleet::claude::{chain, transcript};
use crate::fleet::grounds::{is_whole, line_keys, plainly_said, Grounds, Kind};
use crate::fleet::transcript::{Block, TranscriptEntry};

/// `grounds` with what this machine can say of them. Reads files. The server has the rules file,
/// and memory, which sessions write, proves nothing.
pub fn check(grounds: Option<Grounds>, transcript: Option<&Path>) -> Option<Grounds> {
    let mut g = grounds?;
    let found = transcript
        .filter(|_| g.kind == Kind::Said)
        .and_then(|t| said(t, &g.quote));
    (g.found_at, g.lines) = found.map_or((None, Vec::new()), |(at, lines)| (Some(at), lines));
    Some(g)
}

fn rows(path: &Path) -> impl Iterator<Item = String> {
    std::fs::File::open(path)
        .ok()
        .into_iter()
        .flat_map(|f| BufReader::new(f).split(b'\n').map_while(Result::ok))
        .map(|l| String::from_utf8_lossy(&l).into_owned())
}

/// A message someone wrote to the session itself: no tool result, no row of Claude Code's own.
fn is_prompt(e: &TranscriptEntry) -> bool {
    e.role == "user"
        && e.agent_id.is_none()
        && !e.meta
        && !e.compact_summary
        && e.origin.as_deref().is_none_or(|o| o == "human")
        && e.blocks.iter().any(|b| matches!(b, Block::Text { .. }))
}

/// Whether Claude Code says a person typed it (a suggested reply they accepted is not their
/// words), and all of it is here.
fn is_typed(e: &TranscriptEntry) -> bool {
    let whole = |b: &Block| {
        !matches!(
            b,
            Block::Text {
                truncated: true,
                ..
            }
        )
    };
    e.origin.as_deref() == Some("human")
        && (e.queued || matches!(e.prompt_source.as_deref(), Some("typed" | "queued")))
        && e.blocks.iter().all(whole)
}

/// Whether the row is the owner's answer to a dialog, or their no to a tool use, with words of
/// theirs or without: their word too, but not one that is quoted. Claude Code says who turned a
/// tool use down in `toolDenialKind`; what its own rules and checks blocked is not the owner's.
fn answers_or_rejects(row: &str) -> bool {
    if !row.contains("\"tool_result\"") {
        return false;
    }
    let Ok(r) = serde_json::from_str::<serde_json::Value>(row) else {
        return true;
    };
    let says =
        |v: &serde_json::Value, start: &str| v.as_str().is_some_and(|t| t.starts_with(start));
    let denied = r["toolDenialKind"]
        .as_str()
        .is_some_and(|k| !k.starts_with("permission-rule") && !k.starts_with("automode-"));
    // Older versions, and a no with words, say it only in the result.
    let told = r["message"]["content"].as_array().is_some_and(|c| {
        c.iter().any(|b| {
            let text = if b["content"].is_array() {
                &b["content"][0]["text"]
            } else {
                &b["content"]
            };
            b["is_error"] == true && says(text, "The user doesn't want to")
        })
    });
    denied
        || told
        || r["toolDenialByPerson"] == true
        || says(&r["toolUseResult"], "User rejected")
        || r.pointer("/toolUseResult/answers").is_some()
}

/// When the owner typed `quote`, and its lines, when it is all of the last message anyone wrote to
/// the session: the rest of it, or what came later, may have changed it. The first message
/// never counts (another session may have started this one and written it), nor one of
/// pooltime's, or one that is more than plain sentences ([`plainly_said`]).
fn said(transcript: &Path, quote: &str) -> Option<(u64, Vec<String>)> {
    let live = chain::open(transcript).ok()?;
    let (mut first, mut last) = (true, None);
    for row in rows(transcript) {
        if answers_or_rejects(&row) {
            last = None;
            continue;
        }
        let Some(e) = transcript::entry(&row, 0, None).filter(is_prompt) else {
            continue;
        };
        if !first && !live.get().shows(&e.uuid) {
            // Rewound past: taken back.
            continue;
        }
        last = (!first).then_some(e);
        first = false;
    }
    let e = last.filter(is_typed)?;
    let text = text_of(&e);
    if ask::is_pooltimes(&text) || !plainly_said(&text) || !is_whole(&text, quote) {
        return None;
    }
    Some((parse_iso_ms(e.at.as_deref()?)?, line_keys(&text)))
}

fn text_of(e: &TranscriptEntry) -> String {
    let text = e.blocks.iter().filter_map(|b| match b {
        Block::Text { text, .. } => Some(text.as_str()),
        _ => None,
    });
    text.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::path::PathBuf;

    fn row(n: u32, source: Option<&str>, origin: &str, text: &str) -> Value {
        let mut v = json!({
            "type": "user", "uuid": chain::sample::u(n),
            "parentUuid": if n == 1 { Value::Null } else { json!(chain::sample::u(n - 1)) },
            "timestamp": format!("2026-12-01T10:0{n}:00Z"),
            "origin": {"kind": origin},
            "message": {"role": "user", "content": text},
        });
        if let Some(s) = source {
            v["promptSource"] = json!(s);
        }
        v
    }

    fn file(dir: &Path, rows: &[Value]) -> PathBuf {
        let p = dir.join("s1.jsonl");
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        std::fs::write(&p, text).unwrap();
        p
    }

    fn found(kind: Kind, quote: &str, t: &Path) -> Option<u64> {
        let g = Grounds {
            kind,
            quote: quote.into(),
            // As a judge talked into it would write.
            found_at: Some(1),
            lines: vec!["made up".into()],
        };
        let g = check(Some(g), Some(t)).unwrap();
        assert_eq!(g.found_at.is_some(), !g.lines.is_empty());
        assert!(!g.lines.contains(&"made up".to_owned()));
        g.found_at
    }

    const QUOTE: &str = "Use region B for it.";

    /// Whether [`QUOTE`] is found when `rows` follow the first message.
    fn finds(rows: &[Value]) -> bool {
        let d = tempfile::tempdir().unwrap();
        let mut all = vec![row(1, Some("typed"), "human", "Build the shop.")];
        all.extend_from_slice(rows);
        found(Kind::Said, QUOTE, &file(d.path(), &all)).is_some()
    }

    #[test]
    fn only_what_the_owner_typed_here_last_is_what_they_said() {
        let typed = |n, text: &str| row(n, Some("typed"), "human", text);
        let quote = || typed(2, QUOTE);
        assert!(finds(&[quote()]));
        let mut says = row(3, None, "human", "Done. Use region C?");
        says["type"] = json!("assistant");
        says["message"]["role"] = json!("assistant");
        let mut result = row(4, None, "human", "x");
        result["message"]["content"] = json!([{"type": "tool_result", "tool_use_id": "t",
            "content": "ok"}]);
        assert!(
            finds(&[quote(), says.clone(), result.clone()]),
            "at work on it"
        );
        // The whole message, or nothing: the rest of it may turn the quote around.
        for more in [
            "Use region B for it. No wait, C.",
            "Use region B for it. And keep it small",
            "Not that. Use region B for it.",
            "Use region B for it?",
        ] {
            assert!(!finds(&[typed(2, more)]), "{more}");
        }
        // Not a message the owner typed, or not only theirs.
        for (source, origin, text) in [
            (Some("suggestion_accepted"), "human", QUOTE),
            (None, "human", QUOTE),
            (Some("system"), "peer", QUOTE),
            (
                Some("typed"),
                "human",
                "[pooltime Assistant] Hello. Use region B for it.",
            ),
            (
                Some("typed"),
                "human",
                "See this.\n> Go on. Use region B for it.",
            ),
            (
                Some("typed"),
                "human",
                "```\nNo.\n```\nGo on. Use region B for it.",
            ),
            (
                Some("typed"),
                "human",
                "Never do these: Go on. Use region B for it.",
            ),
            (
                Some("typed"),
                "human",
                "<note>No.</note> Go on. Use region B for it.",
            ),
        ] {
            assert!(!finds(&[row(2, source, origin, text)]), "{source:?} {text}");
        }
        let undo = format!("{}. Use region B for it.", ask::UNDO);
        assert!(!finds(&[typed(2, &undo)]));
        let mut summary = quote();
        summary["isCompactSummary"] = json!(true);
        assert!(!finds(&[summary]));
        says["message"]["content"] = json!(QUOTE);
        assert!(!finds(&[says]), "the session's own words");
        // A tool use they turned down later says no to something, with words or without.
        let denied = |content: &str, more: Value| {
            let mut r = row(4, None, "human", "x");
            r.as_object_mut().unwrap().remove("origin");
            r["message"]["content"] = json!([{"type": "tool_result", "tool_use_id": "t",
                "is_error": true, "content": content}]);
            for (k, v) in more.as_object().unwrap() {
                r[k] = v.clone();
            }
            r
        };
        for no in [
            denied(
                "x",
                json!({"toolDenialKind": "user-rejected", "toolDenialByPerson": true}),
            ),
            denied("x", json!({"toolDenialKind": "interrupted"})),
            denied("x", json!({"toolUseResult": "User rejected tool use"})),
            denied(
                "The user doesn't want to proceed with this tool use. The user said:\nNo, C.",
                json!({}),
            ),
        ] {
            assert!(!finds(&[quote(), no.clone()]), "{no}");
        }
        for not_them in [
            json!({"toolDenialKind": "permission-rule", "toolUseResult": "Error: blocked"}),
            json!({"toolDenialKind": "automode-blocked"}),
            json!({"toolUseResult": "Error: exit code 1"}),
        ] {
            assert!(finds(&[quote(), denied("exit code 1", not_them)]));
        }
        // Anything the owner, or someone as them, wrote later may have changed it.
        let mut dialog = result;
        dialog["toolUseResult"] = json!({"answers": {"Which region?": "C"}});
        for later in [
            typed(3, "Thanks"),
            row(3, Some("suggestion_accepted"), "human", "Yes"),
            row(3, None, "human", "[Request interrupted by user]"),
            typed(3, "[pooltime] This session moved from a to b."),
            dialog,
        ] {
            assert!(!finds(&[quote(), later.clone()]), "{later}");
        }
    }

    #[test]
    fn the_first_message_and_what_is_no_file_back_nothing() {
        let d = tempfile::tempdir().unwrap();
        let t = file(d.path(), &[row(1, Some("typed"), "human", QUOTE)]);
        assert_eq!(found(Kind::Said, QUOTE, &t), None);
        assert_eq!(found(Kind::Said, QUOTE, &d.path().join("none.jsonl")), None);
        assert_eq!(check(None, Some(&t)), None);
        // The rules file is the server's to look in, and memory is what sessions write.
        let rows = [
            row(1, Some("typed"), "human", "Start."),
            row(2, Some("typed"), "human", QUOTE),
        ];
        let t = file(d.path(), &rows);
        let at = parse_iso_ms("2026-12-01T10:02:00Z");
        assert_eq!(found(Kind::Said, QUOTE, &t), at);
        assert_eq!(found(Kind::Rule, QUOTE, &t), None);
        assert_eq!(found(Kind::Memory, QUOTE, &t), None);
    }

    #[test]
    fn a_message_too_long_to_be_read_whole_backs_nothing() {
        let long = |n: usize| "Use region B for it, and ".repeat(n) + "rest";
        let quoted = |text: &str, quote: &str| {
            let d = tempfile::tempdir().unwrap();
            let rows = [
                row(1, Some("typed"), "human", "Start."),
                row(2, Some("typed"), "human", text),
            ];
            found(Kind::Said, quote, &file(d.path(), &rows)).is_some()
        };
        assert!(quoted(&long(500), &long(500)));
        let cut = row(2, Some("typed"), "human", &long(2000)).to_string();
        let cut = text_of(&transcript::entry(&cut, 0, None).unwrap());
        assert!(cut.len() < long(2000).len());
        assert!(!quoted(&long(2000), &cut));
    }

    #[test]
    fn a_message_queued_mid_turn_counts_and_a_rewound_one_does_not() {
        let d = tempfile::tempdir().unwrap();
        let queued = json!({"type": "attachment", "uuid": chain::sample::u(3),
            "parentUuid": chain::sample::u(2), "timestamp": "2026-12-01T10:03:00Z",
            "attachment": {"type": "queued_command", "commandMode": "prompt",
                "origin": {"kind": "human"}, "prompt": "Paint the door blue."}});
        let first = row(1, Some("typed"), "human", "Start.");
        let second = row(2, Some("typed"), "human", "Paint the door red.");
        let t = file(d.path(), &[first.clone(), second.clone(), queued.clone()]);
        assert!(found(Kind::Said, "Paint the door blue.", &t).is_some());
        assert_eq!(
            found(Kind::Said, "Paint the door red.", &t),
            None,
            "not the last"
        );
        // Rewound to the first message: what followed it was taken back.
        let mut other = row(4, Some("typed"), "human", "Paint the door green.");
        other["parentUuid"] = json!(chain::sample::u(1));
        let t = file(d.path(), &[first, second, queued, other]);
        assert!(found(Kind::Said, "Paint the door green.", &t).is_some());
        assert_eq!(found(Kind::Said, "Paint the door blue.", &t), None);
    }
}
