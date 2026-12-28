//! A session's permission prompt as a view is shown it, and what Claude Code's `PermissionRequest`
//! hook prints to allow or deny it once.

use std::collections::HashSet;

use icu_properties::props::{DefaultIgnorableCodePoint, GeneralCategory, Script};
use icu_properties::{CodePointMapData, CodePointSetData};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::claude::peek::redact;
use super::dialog::{self, EVENT};
use super::proto::{
    PermissionPrompt, PromptField, PromptGap, PromptType, HINT_BLANK_RUN, HINT_MIXED_SCRIPTS,
};

/// The most a prompt may say for a view to be shown it, in bytes.
pub const MAX_SHOWN: usize = 32 * 1024;
/// The most fields shown.
const MAX_FIELDS: usize = 64;
/// The most characters of what a session needs.
const MAX_NEEDS: usize = 200;
/// What Claude is told when the owner denies from a view.
pub const DENIED: &str = "The user denied this in pooltime.";

/// Prompts that take more than a yes: a question dialog has its own way ([`dialog`]), and a plan is
/// approved together with the mode it is carried out in.
fn needs_more(tool: &str) -> bool {
    [dialog::TOOL, "ExitPlanMode"].contains(&tool)
}

/// Whether a hook's input, the JSON text `json`, is the same to everybody who reads it. Not with a
/// key twice in an object: readers differ on which one counts. And not with one of the keys that
/// serde_json has for itself (`arbitrary_precision`, `raw_value`): it reads such an object as what is
/// in it, so a view would be shown another call than the tool gets.
pub fn plain(json: &str) -> bool {
    let b = json.as_bytes();
    // The keys so far of each object around this place; an array has none.
    let mut keys: Vec<HashSet<String>> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'{' | b'[' => keys.push(HashSet::new()),
            b'}' | b']' => {
                keys.pop();
            }
            b'"' => {
                let start = i;
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                let Some(text) = json.get(start..=i) else {
                    return false;
                };
                let mut rest = b[i + 1..].iter();
                if rest.find(|c| !c.is_ascii_whitespace()) == Some(&b':') {
                    // As it reads, whatever way it is spelled.
                    let Ok(key) = serde_json::from_str::<String>(text) else {
                        return false;
                    };
                    let own = key.starts_with("$serde_json::private::");
                    if own || !keys.last_mut().is_some_and(|k| k.insert(key)) {
                        return false;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    true
}

/// The owner's answer as the hook is handed it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub allow: bool,
    /// [`digest`] of the prompt it is for.
    pub digest: String,
}

/// The call that Claude Code's input `hook` asks about, where a view can answer that: the tool and
/// its input.
pub fn call(hook: &Value) -> Option<(&str, &Value)> {
    let text = |k: &str| hook.get(k).and_then(Value::as_str);
    let tool = text("tool_name").filter(|t| !t.is_empty() && !needs_more(t))?;
    let input = hook.get("tool_input").filter(|i| i.is_object())?;
    let asks = text("hook_event_name") == Some(EVENT)
        // Nothing is asked there: the call is refused once the hooks are done.
        && text("permission_mode") != Some("dontAsk");
    asks.then_some((tool, input))
}

/// Which call this is, in the session, subagent and folder it is made in. The hook works it out from its own
/// input once more before it says yes.
pub fn digest(hook: &Value) -> Option<String> {
    let (tool, input) = call(hook)?;
    let of = |k: &str| hook.get(k).cloned().unwrap_or_default();
    let all = json!([
        tool,
        input,
        of("session_id"),
        of("agent_id"),
        of("cwd"),
        of("prompt_id")
    ]);
    Some(crate::release::sha256_hex(all.to_string().as_bytes()))
}

/// The prompt as a view is shown it: every field of the call, the credentials in it masked. It can't
/// be allowed from there when that is not all of it.
pub fn shown(hook: &Value, id: &str, now: u64) -> Option<PermissionPrompt> {
    let (tool, input) = call(hook)?;
    let cwd = hook.get("cwd").and_then(Value::as_str).unwrap_or_default();
    let mut gap = None;
    let mut hints = Vec::new();
    let mut left = MAX_SHOWN;
    let mut show = |text: &str| {
        for (hint, has) in [
            (HINT_BLANK_RUN, blank_run(text)),
            (HINT_MIXED_SCRIPTS, mixed_scripts(text)),
        ] {
            if has && !hints.iter().any(|h| h == hint) {
                hints.push(hint.to_owned());
            }
        }
        let (text, why) = whole(text, left);
        left = left.saturating_sub(text.len());
        gap = gap.or(why);
        text
    };
    let (tool, cwd) = (show(tool), show(cwd));
    let agent = (hook.get("agent_id").filter(|a| !a.is_null())).map(|_| {
        let named = hook.get("agent_type").and_then(Value::as_str);
        show(named.unwrap_or("subagent"))
    });
    let fields = input.as_object()?;
    let mut all = Vec::new();
    for (name, value) in fields.iter().take(MAX_FIELDS) {
        // The name first: a long text leaves no room for it.
        let name = show(name);
        let text = match value {
            Value::String(s) => show(s),
            v => show(&v.to_string()),
        };
        let kind = match value {
            Value::String(_) => PromptType::String,
            Value::Number(_) => PromptType::Number,
            Value::Bool(_) => PromptType::Boolean,
            Value::Null => PromptType::Null,
            Value::Array(_) => PromptType::Array,
            Value::Object(_) => PromptType::Object,
        };
        all.push(PromptField { name, kind, text });
    }
    if fields.len() > MAX_FIELDS {
        gap = gap.or(Some(PromptGap::Cut));
    }
    Some(PermissionPrompt {
        id: id.to_owned(),
        digest: digest(hook)?,
        tool,
        input: all,
        cwd,
        agent,
        asked_at: now,
        allowable: gap.is_none(),
        gap,
        hints,
    })
}

/// What a session needs that stands at this prompt, in the words of Claude Code's own list: a line,
/// cut, of what a view may see.
pub fn needs(p: &PermissionPrompt) -> String {
    let main = |k: &&str| p.input.iter().find(|f| f.name == **k);
    let of = ["command", "file_path", "path", "url", "query", "pattern"]
        .iter()
        .find_map(main);
    let line = of.map_or("", |f| &f.text).split_whitespace();
    let line = line.collect::<Vec<_>>().join(" ");
    let all = match line.is_empty() {
        true => format!("approve {}", p.tool),
        false => format!("approve {}: {line}", p.tool),
    };
    match all.chars().count() > MAX_NEEDS {
        true => all.chars().take(MAX_NEEDS - 1).chain(['…']).collect(),
        false => all,
    }
}

/// `text` as a view is shown it with `room` bytes left, and what it lacks.
fn whole(text: &str, room: usize) -> (String, Option<PromptGap>) {
    let mut said = redact(text);
    let mut gap = None;
    if said != text {
        gap = Some(PromptGap::Hidden);
    } else if text.chars().any(|c| !seen(c)) {
        gap = Some(PromptGap::Unseen);
    }
    if said.len() > room {
        let at = (0..=room).rev().find(|i| said.is_char_boundary(*i));
        said.truncate(at.unwrap_or(0));
        gap = Some(PromptGap::Cut);
    }
    (said, gap)
}

/// Whether a character shows as itself. Not one that shows as nothing, turns the text around, looks
/// like a plain space or line end and is none, or means something only here or in a later Unicode.
fn seen(c: char) -> bool {
    use GeneralCategory as Is;
    match c {
        '\n' | '\t' | ' ' => return true,
        // Blank, though symbols and a mark by category; and two that stand for something else.
        '\u{2800}' | '\u{1d159}' | '\u{16fe4}' | '\u{fffc}' | '\u{fffd}' => return false,
        _ => {}
    }
    let hidden = matches!(
        CodePointMapData::<Is>::new().get(c),
        Is::Control
            | Is::Format
            | Is::Surrogate
            | Is::PrivateUse
            | Is::Unassigned
            | Is::LineSeparator
            | Is::ParagraphSeparator
            | Is::SpaceSeparator
    );
    !hidden && !CodePointSetData::new::<DefaultIgnorableCodePoint>().contains(c)
}

/// Whether there is a run of blanks in `text` that may push what follows out of sight.
fn blank_run(text: &str) -> bool {
    let (mut columns, mut lines) = (0, 0);
    text.chars().any(|c| {
        match c {
            ' ' => columns += 1,
            '\t' => columns += 8,
            '\n' => (columns, lines) = (0, lines + 1),
            _ => (columns, lines) = (0, 0),
        }
        columns >= 40 || lines > 3
    })
}

/// Whether a word in `text` has letters of two scripts. Those of Chinese, Japanese and Korean count
/// for none: they stand beside each other and beside Latin ones in plain text.
fn mixed_scripts(text: &str) -> bool {
    let scripts = CodePointMapData::<Script>::new();
    let mut word = None;
    text.chars().any(|c| {
        let its = scripts.get(c);
        if its == Script::Common {
            // Digits and the like are in a word, everything else ends it.
            word = word.filter(|_| c.is_alphanumeric());
            return false;
        }
        let beside = [
            Script::Inherited,
            Script::Han,
            Script::Hiragana,
            Script::Katakana,
            Script::Bopomofo,
            Script::Hangul,
        ];
        if beside.contains(&its) {
            return false;
        }
        word.replace(its).is_some_and(|before| before != its)
    })
}

/// What the hook prints for its input `hook` to give the owner's `verdict`: for this one time, with
/// the call as it is. `None` when the verdict is for another call: then nothing is printed, and the
/// prompt stays open.
pub fn output(hook: &Value, verdict: &Verdict) -> Option<Value> {
    if digest(hook)? != verdict.digest {
        return None;
    }
    let decision = match verdict.allow {
        true => json!({"behavior": "allow"}),
        false => json!({"behavior": "deny", "message": DENIED}),
    };
    Some(json!({"hookSpecificOutput": {"hookEventName": EVENT, "decision": decision}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(tool: &str, input: Value) -> Value {
        json!({"session_id": "s", "transcript_path": "/t.jsonl", "cwd": "/w/shop",
            "prompt_id": "u1", "permission_mode": "default",
            "hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": input,
            "permission_suggestions": [{"type": "setMode", "mode": "acceptEdits"}]})
    }

    fn bash(command: &str) -> Value {
        hook(
            "Bash",
            json!({"command": command, "description": "Push it"}),
        )
    }

    #[test]
    fn a_prompt_is_shown_whole() {
        let command = "git push \\\n\torigin main";
        let mut h = hook(
            "Bash",
            json!({"command": command, "timeout": 5, "dangerouslyDisableSandbox": true}),
        );
        let p = shown(&h, "p1", 7).unwrap();
        let of = |k: &str| p.input.iter().find(|f| f.name == k).unwrap().text.clone();
        assert_eq!(of("command"), command);
        assert_eq!(
            (of("timeout"), of("dangerouslyDisableSandbox")),
            ("5".into(), "true".into())
        );
        assert_eq!(p.input.len(), 3);
        assert_eq!((p.tool.as_str(), p.cwd.as_str()), ("Bash", "/w/shop"));
        assert_eq!((p.id.as_str(), p.asked_at, &p.agent), ("p1", 7, &None));
        assert_eq!((p.allowable, p.gap), (true, None));
        assert_eq!(needs(&p), "approve Bash: git push \\ origin main");
        h["agent_id"] = json!("a1");
        h["agent_type"] = json!("general-purpose");
        let p = shown(&h, "p1", 7).unwrap();
        assert_eq!(p.agent.as_deref(), Some("general-purpose"));
        // Letters of any language are fine.
        assert!(
            shown(&bash("echo Grüße 你好 🙂"), "p", 0)
                .unwrap()
                .allowable
        );
    }

    #[test]
    fn what_is_not_all_shown_cant_be_allowed() {
        let long = "x".repeat(MAX_SHOWN + 1);
        let many: serde_json::Map<_, _> = (0..=MAX_FIELDS)
            .map(|i| (format!("f{i}"), json!(i)))
            .collect();
        for (h, gap) in [
            (
                // Made up, and in two pieces so the leak scan doesn't take it for a real one.
                bash(concat!(
                    "curl -H 'Authorization: Bea",
                    "rer abcdefgh12345678' x"
                )),
                PromptGap::Hidden,
            ),
            (bash("ls\u{202e}cod.exe"), PromptGap::Unseen),
            (bash("rm a\u{200b}b"), PromptGap::Unseen),
            (bash("rm a\u{a0}b"), PromptGap::Unseen),
            (bash("rm \u{e0061}"), PromptGap::Unseen),
            (bash("echo ok\rrm -rf x"), PromptGap::Unseen),
            (bash("echo \u{1b}[8m"), PromptGap::Unseen),
            (hook("Ba\u{200b}sh", json!({})), PromptGap::Unseen),
            (hook("T", json!({"a\u{200b}": 1})), PromptGap::Unseen),
            (
                hook("T", json!({"deep": {"a": "\u{202e}"}})),
                PromptGap::Unseen,
            ),
            (bash(&long), PromptGap::Cut),
            (hook("T", Value::Object(many)), PromptGap::Cut),
        ] {
            let p = shown(&h, "p", 0).unwrap();
            assert_eq!(
                (p.allowable, p.gap),
                (false, Some(gap)),
                "{:.80}",
                h["tool_input"].to_string()
            );
        }
        let p = shown(&bash(&long), "p", 0).unwrap();
        let size: usize = p.input.iter().map(|f| f.name.len() + f.text.len()).sum();
        assert!(size <= MAX_SHOWN, "{size}");
        assert_eq!(needs(&p).chars().count(), MAX_NEEDS);
    }

    #[test]
    fn a_character_that_doesnt_show_is_never_taken_as_shown() {
        for range in [
            0x00..=0x08,
            0x0b..=0x1f,
            0x7f..=0xa0,
            0xad..=0xad,
            0x34f..=0x34f,
            0x600..=0x605,
            0x61c..=0x61c,
            0x6dd..=0x6dd,
            0x70f..=0x70f,
            0x8e2..=0x8e2,
            0x115f..=0x1160,
            0x1680..=0x1680,
            0x17b4..=0x17b5,
            0x180b..=0x180f,
            0x2000..=0x200f,
            0x2028..=0x202f,
            0x205f..=0x206f,
            0x2800..=0x2800,
            0x3000..=0x3000,
            0x3164..=0x3164,
            // Private use.
            0xe000..=0xf8ff,
            0xfdd0..=0xfdef,
            0xfe00..=0xfe0f,
            0xfeff..=0xfeff,
            0xffa0..=0xffa0,
            0xfff0..=0xffff,
            0x110bd..=0x110bd,
            0x13430..=0x1343f,
            0x16fe4..=0x16fe4,
            0x1bca0..=0x1bca3,
            0x1d159..=0x1d159,
            0x1d173..=0x1d17a,
            0x1fffe..=0x1ffff,
            // Not assigned.
            0x50000..=0x500ff,
            0xe0000..=0xe0fff,
            0xf0000..=0xf00ff,
            0x10ff00..=0x10ffff,
        ] {
            for c in range.filter_map(char::from_u32) {
                assert!(!seen(c), "U+{:04X}", c as u32);
            }
        }
        for c in "\n\t aZ0~é ü ñ я Ω א ب 你 好 か 한 ก ा 🙂 — … “ € → │ ".chars()
        {
            assert!(seen(c), "{c:?}");
        }
        let p = shown(&bash("rm a\u{206a}b"), "p", 0).unwrap();
        assert_eq!((p.allowable, p.gap), (false, Some(PromptGap::Unseen)));
    }

    /// What serde_json makes of its own keys is not what the tool gets.
    #[test]
    fn a_call_that_reads_in_two_ways_is_nobodys() {
        let number = r#"{"$serde_json::private::Number": "5"}"#;
        let raw = r#"{"$serde_json::private::RawValue": "\"ls\""}"#;
        assert!(serde_json::from_str::<Value>(number).unwrap().is_number());
        assert!(serde_json::from_str::<Value>(raw).unwrap().is_string());
        for text in [
            number,
            raw,
            r#"{"a": [1, {"\u0024serde_json::private::RawValue" : "1"}]}"#,
            r#"{"a": {"b": "\"", "\u0024serde_json::priv\u0061te::Number":"1"}}"#,
            r#"{"x": 1, "$serde_json::private::Number": "5"}"#,
            r#"{"command": "ls", "command": "rm"}"#,
            r#"{"command": "ls", "c\u006fmmand": "rm"}"#,
            r#"[{"a": {"b": 1}, "c": [], "a": 2}]"#,
            "{\"a",
            "\"a\\",
        ] {
            assert!(!plain(text), "{text}");
        }
        for text in [
            "{}",
            r#"{"a": {"a": [{"a": 1}, {"a": 2}], "b": "a"}, "b": ["a", "a", "a"]}"#,
            // In a text it is just that.
            r#"{"command": "echo '$serde_json::private::Number'", "b": "\"a\": {"}"#,
            r#"{"é": "\\", "e\u0301": "\\\""}"#,
        ] {
            assert!(serde_json::from_str::<Value>(text).is_ok(), "{text}");
            assert!(plain(text), "{text}");
        }
        assert!(plain(&bash("a \"b\": {} \\").to_string()));
    }

    #[test]
    fn what_looks_the_same_is_told_apart_by_its_type() {
        let h = hook(
            "T",
            json!({"a": "5", "b": 5, "c": "{}", "d": {}, "e": "null", "f": null,
                "g": "true", "h": true, "i": []}),
        );
        let p = serde_json::to_value(shown(&h, "p", 0).unwrap()).unwrap();
        let of = |f: &Value| [f["type"].clone(), f["text"].clone()];
        let all: Vec<_> = p["input"].as_array().unwrap().iter().map(of).collect();
        assert_eq!(
            json!(all),
            json!([
                ["string", "5"],
                ["number", "5"],
                ["string", "{}"],
                ["object", "{}"],
                ["string", "null"],
                ["null", "null"],
                ["string", "true"],
                ["boolean", "true"],
                ["array", "[]"]
            ])
        );
    }

    #[test]
    fn what_is_easily_overlooked_is_hinted_at() {
        let blank = [HINT_BLANK_RUN];
        let mixed = [HINT_MIXED_SCRIPTS];
        let both = [HINT_BLANK_RUN, HINT_MIXED_SCRIPTS];
        let far = format!("ls{}; rm x", " ".repeat(40));
        let long = format!("{far}{}", "x".repeat(MAX_SHOWN));
        for (command, hints) in [
            ("ls\n\n\n\nrm x", &blank[..]),
            ("ls\n \n\t\n \nrm x", &blank[..]),
            (&far, &blank[..]),
            ("ls\t\t\t\t\t; rm x", &blank[..]),
            // The part that is cut off, too.
            (&long, &blank[..]),
            ("curl p\u{430}ypal.com", &mixed[..]),
            ("ls r\u{435}2", &mixed[..]),
            ("ls \u{3b1}b\n\n\n\n", &both[..]),
            ("ls\n\n\nrm x", &[]),
            ("if a:\n                        b", &[]),
            ("git commit -m 'Привет, мир: fix ü' # Ωμέγα x", &[]),
            ("echo 日本語textの ファイルname 한국어x µs 10µ", &[]),
        ] {
            let p = shown(&bash(command), "p", 0).unwrap();
            assert_eq!(p.hints, hints, "{command:.60?}");
        }
        // Wherever it is.
        let p = shown(&hook("T", json!({"p\u{430}th": 1})), "p", 0).unwrap();
        assert_eq!(p.hints, mixed);
        assert!(p.allowable, "a hint is no gap");
    }

    #[test]
    fn the_text_of_a_prompt_stays_out_of_logs() {
        let p = shown(&bash("rm the-secret-plan"), "p", 0).unwrap();
        assert!(!format!("{p:?}").contains("secret-plan"));
    }

    #[test]
    fn only_a_plain_yes_or_no_is_answered_from_a_view() {
        assert!(call(&bash("ls")).is_some());
        let with = |k: &str, v: Value| {
            let mut h = bash("ls");
            h[k] = v;
            h
        };
        for h in [
            hook("AskUserQuestion", json!({"questions": []})),
            hook("ExitPlanMode", json!({"plan": "x"})),
            hook("", json!({})),
            hook("Bash", json!("ls")),
            with("hook_event_name", json!("PreToolUse")),
            with("permission_mode", json!("dontAsk")),
            json!({}),
            Value::Null,
        ] {
            assert_eq!(call(&h), None, "{h}");
            assert!(shown(&h, "p", 0).is_none() && digest(&h).is_none());
        }
    }

    #[test]
    fn an_answer_is_for_that_call_alone_and_for_once() {
        let h = bash("git push");
        let verdict = |allow| Verdict {
            allow,
            digest: digest(&h).unwrap(),
        };
        let out = output(&h, &verdict(true)).unwrap();
        // Nothing beside the yes: no rule, no mode, no other input.
        let yes = json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest",
            "decision": {"behavior": "allow"}}});
        assert_eq!(out, yes);
        let out = output(&h, &verdict(false)).unwrap();
        let decision = &out["hookSpecificOutput"]["decision"];
        assert_eq!(decision, &json!({"behavior": "deny", "message": DENIED}));

        for (k, v) in [
            ("tool_name", json!("Monitor")),
            (
                "tool_input",
                json!({"command": "git push -f", "description": "Push it"}),
            ),
            ("tool_input", json!({"command": "git push"})),
            ("session_id", json!("s2")),
            ("agent_id", json!("a1")),
            ("cwd", json!("/w/other")),
            ("prompt_id", json!("u2")),
        ] {
            let mut other = h.clone();
            other[k] = v;
            assert_eq!(output(&other, &verdict(true)), None, "{k}");
            assert_eq!(output(&other, &verdict(false)), None, "{k}");
        }
    }
}
