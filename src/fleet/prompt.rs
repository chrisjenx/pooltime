//! A session's permission prompt as a view is shown it, and what Claude Code's `PermissionRequest`
//! hook prints to allow or deny it once.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::claude::peek::redact;
use super::dialog::{self, EVENT};
use super::looks::unseen;
use super::proto::{PermissionPrompt, PromptField, PromptGap};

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
    let mut left = MAX_SHOWN;
    let mut show = |text: &str| {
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
        all.push(PromptField { name, text });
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

/// Whether a character shows as itself. Not one that shows as nothing, turns the text around, or
/// looks like a plain space or line end and is none.
fn seen(c: char) -> bool {
    match c {
        '\n' | '\t' | ' ' => true,
        _ => {
            !(c.is_control()
                || c.is_whitespace()
                || unseen(c)
                || matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
                    | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}' | '\u{2800}' | '\u{3164}'
                    | '\u{fe00}'..='\u{fe0f}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffd}'
                    | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
                    | '\u{e0000}'..='\u{e0fff}'))
        }
    }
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
