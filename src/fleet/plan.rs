//! An answer to a session's plan (Claude Code's `ExitPlanMode`): what the owner's words say to it
//! ([`Answer::of`]), and what Claude Code's `PermissionRequest` hook prints for that ([`output`]).
//!
//! Only words that say yes and nothing else approve a plan. Any others go to Claude as what it is to
//! change, and the session goes on planning.

use pooltime_plugin::WholePlan;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::claude::arrived;
use super::claude::peek::redact;
use super::dialog::EVENT;
use super::proto::OpenPlan;

/// The tool whose prompt this is.
pub const TOOL: &str = arrived::PLAN;
/// What Claude is told before the owner's words. Its end is how a reply is found again there
/// ([`arrived`]), as in Claude Code's own.
const REFUSED: &str =
    "The user has not approved this plan: keep planning. In pooltime the user said:\n";
/// The most of a plan that a view is told, in bytes.
const MAX_SHOWN: usize = 8 * 1024;
/// The same for a view that asks for this one plan ([`whole`]).
const MAX_WHOLE: usize = 256 * 1024;

/// The owner's answer to the plan `dialog`, as the hook beside it is handed it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// The id of the call.
    pub dialog: String,
    /// Not approved: what the owner said.
    pub refused: Option<String>,
}

impl Answer {
    /// What `words` say to the plan `dialog`.
    pub fn of(dialog: &str, words: &str) -> Answer {
        Answer {
            dialog: dialog.to_owned(),
            refused: (!approves(words)).then(|| words.trim().to_owned()),
        }
    }
}

/// Whether `words` say yes and nothing else: no question, no image, nothing that isn't a word.
pub fn approves(words: &str) -> bool {
    let plain = |c: char| c.is_alphanumeric() || c.is_whitespace() || ",.!'’".contains(c);
    words.chars().all(plain) && arrived::says_yes(words)
}

/// The text of the plan that Claude Code's input `hook` asks about. `None` for a subagent's, which no
/// view shows, and for anything else.
pub fn text(hook: &Value) -> Option<&str> {
    let of = |k: &str| hook.get(k).and_then(Value::as_str);
    let its = of("tool_name") == Some(TOOL)
        && of("hook_event_name") == Some(EVENT)
        && hook.get("agent_id").is_none_or(Value::is_null);
    let plan = its.then(|| hook.pointer("/tool_input/plan")?.as_str())?;
    plan.filter(|p| !p.trim().is_empty())
}

/// What the hook with the input `hook` prints for `answer`. A yes has the call's own input with it, as
/// it is: Claude Code (2.1.358) takes none without. The session then has the permission mode it was in
/// before it planned.
pub fn output(hook: &Value, answer: &Answer) -> Option<Value> {
    text(hook)?;
    let decision = match &answer.refused {
        None => json!({"behavior": "allow", "updatedInput": hook.get("tool_input")?}),
        Some(words) => json!({"behavior": "deny", "message": refusal(words)}),
    };
    Some(json!({"hookSpecificOutput": {"hookEventName": EVENT, "decision": decision}}))
}

/// What Claude is told of a plan that the owner sent back with `words`.
pub fn refusal(words: &str) -> String {
    format!("{REFUSED}{words}")
}

/// The plan `text` of the call `id`, as a view is shown it.
pub fn shown(id: &str, text: &str) -> OpenPlan {
    let (text, cut) = start(text, MAX_SHOWN);
    OpenPlan {
        id: id.to_owned(),
        text,
        cut,
    }
}

/// The same for a view that opened it: all of it, but for one that nobody reads.
pub fn whole(id: &str, text: &str) -> WholePlan {
    let (text, cut) = start(text, MAX_WHOLE);
    WholePlan {
        id: id.to_owned(),
        text,
        cut,
    }
}

/// `text`, masked, up to `most` bytes of it, and whether that is only its start.
fn start(text: &str, most: usize) -> (String, bool) {
    let mut text = redact(text.trim());
    let cut = text.len() > most;
    if cut {
        text.truncate(text.floor_char_boundary(most));
    }
    (text, cut)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook() -> Value {
        json!({"session_id": "s", "hook_event_name": EVENT, "tool_name": TOOL,
            "permission_mode": "plan", "tool_input": {"plan": "1. Do it.", "planFilePath": "/p.md"}})
    }

    #[test]
    fn only_a_plain_yes_approves() {
        for yes in [
            "Yes, go ahead with the plan.", // the phone app's button
            "yes",
            " OK, looks good! ",
            "Approve",
        ] {
            assert_eq!(Answer::of("p1", yes).refused, None, "{yes}");
        }
        for no in [
            "No, keep planning: go ahead",
            "no",
            "ok?",
            "yes?",
            "ok 👎",
            "Yes, but use Postgres",
            "yes, and the tests too",
            "yes [Image #1]",
            "do the plan",
            "/ok",
            "...",
        ] {
            assert_eq!(Answer::of("p1", no).refused.as_deref(), Some(no), "{no}");
        }
    }

    #[test]
    fn a_yes_has_the_plans_own_input_and_a_no_the_words() {
        let of = |words| {
            let out = output(&hook(), &Answer::of("p1", words)).unwrap();
            out["hookSpecificOutput"]["decision"].clone()
        };
        assert_eq!(
            of("yes"),
            json!({"behavior": "allow", "updatedInput": hook()["tool_input"]})
        );
        let no = of("No, keep planning: tests\nfirst");
        assert_eq!(no["behavior"], "deny");
        let message = no["message"].as_str().unwrap();
        assert!(message.ends_with("the user said:\nNo, keep planning: tests\nfirst"));
    }

    #[test]
    fn it_answers_nothing_but_the_sessions_own_plan() {
        for (key, value) in [
            ("tool_name", json!("Bash")),
            ("tool_name", json!("AskUserQuestion")),
            ("hook_event_name", json!("PreToolUse")),
            ("agent_id", json!("a1")),
            ("tool_input", json!({})),
            ("tool_input", json!({"plan": " "})),
        ] {
            let mut h = hook();
            h[key] = value;
            assert_eq!(output(&h, &Answer::of("p1", "yes")), None, "{h}");
        }
    }

    #[test]
    fn a_view_is_shown_the_plan_masked_and_its_start_when_it_is_long() {
        let p = shown("p1", "Use xoxb-FAKE-0000-abcdef\n");
        assert!(!p.text.contains("FAKE") && !p.cut, "{p:?}");
        let p = shown("p1", &"é".repeat(MAX_SHOWN));
        assert!(p.cut && p.text.len() <= MAX_SHOWN);
        // The one that was opened is there whole, and masked too.
        let long = format!(
            "Use xoxb-FAKE-0000-abcdef\n{}the end",
            "- a step\n".repeat(2000)
        );
        let w = whole("p1", &long);
        assert!(!w.cut && w.text.ends_with("the end") && !w.text.contains("FAKE"));
        assert!(whole("p1", &"é".repeat(MAX_WHOLE)).cut);
    }
}
