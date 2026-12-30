//! A session's permission prompt as a view is shown it, and what Claude Code's `PermissionRequest`
//! hook prints to allow or deny it once.

use std::collections::HashSet;

use icu_properties::props::{DefaultIgnorableCodePoint, GeneralCategory, GraphemeClusterBreak};
use icu_properties::{CodePointMapData, CodePointSetData};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use unicode_width::UnicodeWidthChar;

use super::claude::peek::redact;
use super::dialog::{self, EVENT};
use super::proto::{
    OddChar, PermissionPrompt, PromptField, PromptGap, PromptType, HINT_BLANK_RUN, HINT_ODD,
};

/// The most a prompt may say for a view to be shown it, in bytes.
pub const MAX_SHOWN: usize = 32 * 1024;
/// The most fields shown.
pub const MAX_FIELDS: usize = 64;
/// The most odd characters named of a field.
const MAX_ODD: usize = 200;
/// The most characters of what a session needs.
const MAX_NEEDS: usize = 200;
/// What Claude is told when the owner denies from a view.
pub const DENIED: &str = "The user denied this in pooltime.";
/// The most characters that go with it.
pub const MAX_WORDS: usize = 2000;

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
    /// What the owner has to say to a no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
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

/// Which call this is whenever it is made: [`digest`] without the turn and the subagent.
pub fn same(hook: &Value) -> Option<String> {
    let (tool, input) = call(hook)?;
    let of = |k: &str| hook.get(k).cloned().unwrap_or_default();
    let all = json!([tool, input, of("session_id"), of("cwd")]);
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
    // What is shown of a text, or of a `name`, and how many odd characters all of it has.
    let mut show = |text: &str, json: bool, name: bool| {
        // Of what is masked or cut off, too.
        let count = odd(text, json).len();
        for (hint, has) in [(HINT_BLANK_RUN, blank_run(text)), (HINT_ODD, count > 0)] {
            if has && !hints.iter().any(|h| h == hint) {
                hints.push(hint.to_owned());
            }
        }
        let (text, why) = whole(text, left);
        left = left.saturating_sub(text.len());
        // One that is cut counts most: what a view says of the rest is only of what is there.
        let cut = why.filter(|w| *w == PromptGap::Cut);
        gap = cut
            .or(gap)
            .or(why)
            .or((name && !one_line(&text)).then_some(PromptGap::Unseen));
        (text, count)
    };
    let mut odd_in = Vec::new();
    let mut part = |name: &str, (text, odd): (String, usize)| {
        if odd > 0 {
            odd_in.push(name.to_owned());
        }
        text
    };
    let (tool, cwd) = (
        part("tool", show(tool, false, true)),
        part("cwd", show(cwd, false, true)),
    );
    let agent = (hook.get("agent_id").filter(|a| !a.is_null())).map(|_| {
        let named = hook.get("agent_type").and_then(Value::as_str);
        part("agent", show(named.unwrap_or("subagent"), false, true))
    });
    let fields = input.as_object()?;
    let mut all = Vec::new();
    for (key, value) in fields.iter().take(MAX_FIELDS) {
        // The name first: a long text leaves no room for it.
        let (name, odd_name) = show(key, false, true);
        let (json, all_of_it) = match value {
            Value::String(s) => (false, s.clone()),
            v => (true, v.to_string()),
        };
        let (text, count) = show(&all_of_it, json, false);
        let mut odd = odd(&text, json);
        if text != all_of_it {
            // The mask's own dots.
            odd.retain(|o| o.char != '•');
        }
        odd.truncate(MAX_ODD);
        let kind = match value {
            Value::String(_) => PromptType::String,
            Value::Number(_) => PromptType::Number,
            Value::Bool(_) => PromptType::Boolean,
            Value::Null => PromptType::Null,
            Value::Array(_) => PromptType::Array,
            Value::Object(_) => PromptType::Object,
        };
        all.push(PromptField {
            kind,
            length: text.chars().count(),
            lines: 1 + text.matches('\n').count(),
            odd_more: count > odd.len(),
            odd,
            odd_name: odd_name > 0,
            deletes: match value {
                Value::String(_) if key == "command" => deletes(&text),
                _ => Vec::new(),
            },
            name,
            text,
        });
    }
    if fields.len() > MAX_FIELDS {
        gap = Some(PromptGap::Cut);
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
        odd_in,
        asked_before: None,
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
pub fn seen(c: char) -> bool {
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

/// Whether a name is what it looks like within a line: a line end or a tab in it, or a blank at its
/// edge, is easily taken for the end of it.
fn one_line(name: &str) -> bool {
    !name.contains(['\n', '\t']) && name.trim() == name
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

/// Whether a character has no place of its own in a line: it has no width, or is drawn with the one
/// before it, as an accent is.
pub fn joins(c: char) -> bool {
    use GeneralCategory as Is;
    use GraphemeClusterBreak as Break;
    let mark = matches!(
        CodePointMapData::<Is>::new().get(c),
        Is::NonspacingMark | Is::SpacingMark | Is::EnclosingMark
    );
    let joined = matches!(
        CodePointMapData::<Break>::new().get(c),
        Break::Extend | Break::SpacingMark | Break::ZWJ | Break::V | Break::T
    );
    mark || joined || (!c.is_control() && c.width() == Some(0))
}

/// The characters in `text` that aren't ASCII and stand in a word, path or option with some that
/// are, and those that join what is ASCII, a blank or nothing ([`joins`]). In a `json` text the strings count, each by itself, and an escape is what it stands for: the
/// `n` of a line end is no letter.
fn odd(text: &str, json: bool) -> Vec<OddChar> {
    let mut all = Vec::new();
    // Those of the word so far, whether it has ASCII ones, and whether it has begun.
    let (mut word, mut ascii, mut begun) = (Vec::new(), false, false);
    // Those that join, and whether one that comes now would be one.
    let (mut joined, mut bare) = (Vec::new(), true);
    let mut chars = text.chars().enumerate();
    while let Some((at, c)) = chars.next() {
        let (char, ends) = match c {
            '"' if json => (c, true),
            '\\' if json => (unescaped(&mut chars.by_ref().map(|(_, c)| c)), false),
            c => (c, false),
        };
        bare = char.is_ascii() || char.is_whitespace() || (bare && joins(char));
        if bare && joins(char) {
            joined.push(OddChar { at, char });
        }
        if ends || char.is_whitespace() {
            if ascii {
                all.append(&mut word);
            }
            word.clear();
            (ascii, begun) = (false, false);
            continue;
        }
        match char {
            // Around a word of any language. It begins after them, for a shell too.
            '"' | '\'' | '(' | ')' | '[' | ']' => continue,
            // Within or after one, but before it they mean something: an option, a hidden file.
            '-' | '.' | ',' | ':' | ';' | '!' | '?' => ascii |= !begun,
            c if c.is_ascii() => ascii = true,
            char => word.push(OddChar { at, char }),
        }
        begun = true;
    }
    if ascii {
        all.append(&mut word);
    }
    all.append(&mut joined);
    all.sort_by_key(|o| o.at);
    all.dedup_by_key(|o| o.at);
    all
}

/// Whether all characters in `name` that [`odd`] would name are spelled out where it is drawn, and
/// there are some: those look like no other.
pub fn only_spelled(name: &str) -> bool {
    let spelled = |c: char| !seen(c) || joins(c);
    name.contains(spelled) && odd(name, false).iter().all(|o| spelled(o.char))
}

/// The lines of a shell's `command`, by their number from 1, that seem to delete something for good.
/// It goes by words alone and knows no quotes: a line that only speaks of it counts as well, and what a
/// script does that it starts doesn't show.
pub(super) fn deletes(command: &str) -> Vec<usize> {
    // `2>&1` ends no command.
    let command = command.replace(">&", "> ");
    let mut found = std::collections::BTreeSet::new();
    // The words of the one command so far, with the lines they are on.
    let mut words: Vec<(usize, &str)> = Vec::new();
    for (n, line) in command.split('\n').enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let goes_on = line.ends_with('\\');
        for (i, part) in line
            .split([';', '|', '&', '(', ')', '{', '}', '`'])
            .enumerate()
        {
            if i > 0 {
                found.extend(deleting(&words));
                words.clear();
            }
            let part = part.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\''));
            let part = part.map(|w| w.trim_start_matches('\\'));
            words.extend(part.filter(|w| !w.is_empty()).map(|w| (n + 1, w)));
        }
        if !goes_on {
            found.extend(deleting(&words));
            words.clear();
        }
    }
    found.extend(deleting(&words));
    found.into_iter().collect()
}

/// The lines of the words that make one command delete something.
fn deleting(words: &[(usize, &str)]) -> Vec<usize> {
    let mut lines = Vec::new();
    let name = |w: &str| w.rsplit('/').next().unwrap_or(w).to_ascii_lowercase();
    // From the first of `tools` on: its line, and the words after it.
    let after = |tools: &[&str]| {
        let at = (words.iter()).position(|(_, w)| tools.contains(&name(w).as_str()))?;
        Some((words[at].0, &words[at + 1..]))
    };
    for (n, w) in words {
        let w = name(w);
        let whole = [
            "rm",
            "rmdir",
            "unlink",
            "shred",
            "srm",
            "truncate",
            "wipefs",
            "rimraf",
            "remove-item",
            "-delete",
        ];
        if whole.contains(&w.as_str()) || w.starts_with("mkfs") || w.starts_with("--delete") {
            lines.push(*n);
        }
    }
    // An option of one letter, alone or among others.
    let short = |w: &str, c: char| w.starts_with('-') && !w.starts_with("--") && w.contains(c);
    if let Some((n, rest)) = after(&["git"]) {
        // Which of its commands, after its own options: some of those take a word more.
        let (mut its, mut takes) = (Vec::new(), false);
        for (_, w) in rest {
            let own = its.is_empty() && w.starts_with('-');
            if !own && !takes {
                its.push(*w);
            }
            takes = own && ["-C", "-c", "--git-dir", "--work-tree"].contains(w);
        }
        let (sub, second) = (its.first().copied(), its.get(1).copied());
        for (m, w) in rest {
            let force = short(w, 'f') || w.starts_with("--force");
            let gone = match sub.unwrap_or_default() {
                "clean" | "restore" | "filter-branch" | "filter-repo" => Some(*w) == sub,
                "reset" => *w == "--hard",
                "push" => {
                    let from = w.starts_with(['+', ':']);
                    force || from || short(w, 'd') || ["--mirror", "--prune"].contains(w)
                }
                "branch" => short(w, 'D') || short(w, 'd'),
                "tag" | "update-ref" => short(w, 'd'),
                "checkout" => force || ["--", "."].contains(w),
                "switch" => force || *w == "--discard-changes",
                "stash" => Some(*w) == second && ["drop", "clear"].contains(w),
                "worktree" => Some(*w) == second && *w == "remove",
                "reflog" => Some(*w) == second && *w == "expire",
                _ => false,
            };
            if gone {
                lines.extend([n, *m]);
            }
        }
    }
    if let Some((n, rest)) = after(&["dd"]) {
        lines.extend(rest.iter().any(|(_, w)| w.starts_with("of=")).then_some(n));
    }
    let clouds = [
        "kubectl",
        "helm",
        "gh",
        "docker",
        "podman",
        "terraform",
        "tofu",
        "aws",
        "gcloud",
        "az",
        "heroku",
        "fly",
        "flyctl",
        "vercel",
        "supabase",
    ];
    if let Some((n, rest)) = after(&clouds) {
        let verbs = ["delete", "destroy", "prune", "purge", "uninstall", "remove"];
        // Not what an option after the command says, as `--title` does.
        let first = rest.iter().position(|(_, w)| !w.starts_with('-'));
        let from = first.unwrap_or(rest.len());
        let its = (rest[from..].iter()).take_while(|(_, w)| !w.starts_with('-'));
        let of = |w: &str| verbs.contains(&w) || w.starts_with("delete-");
        lines.extend(its.filter(|(_, w)| of(w)).flat_map(|(m, _)| [n, *m]));
    }
    for pair in words.windows(2) {
        let (a, b) = (name(pair[0].1), name(pair[1].1));
        let drops = ["table", "database", "schema"].contains(&b.as_str());
        let asks = ["-x", "--request", "--method"].contains(&a.as_str()) && b == "delete";
        if (a == "drop" && drops) || (a == "delete" && b == "from") || asks {
            lines.push(pair[0].0);
        }
    }
    lines
}

/// What an escape in a JSON text stands for, whose backslash was read from `chars` already.
fn unescaped(chars: &mut impl Iterator<Item = char>) -> char {
    match chars.next() {
        Some('n') => '\n',
        Some('t') => '\t',
        Some('r') => '\r',
        Some('f') => '\u{c}',
        Some('b') => '\u{8}',
        Some('u') => {
            let code: String = chars.take(4).collect();
            let code = u32::from_str_radix(&code, 16).ok();
            code.and_then(char::from_u32).unwrap_or('\u{1}')
        }
        c => c.unwrap_or('\\'),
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
        false => {
            let words = (verdict.words.as_deref()).map(|w| format!(" They said: {w}"));
            let message = format!("{DENIED}{}", words.unwrap_or_default());
            json!({"behavior": "deny", "message": message})
        }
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

    /// A line end is as good as none in a view's line of its own.
    #[test]
    fn a_name_that_isnt_one_line_cant_be_allowed() {
        for name in [
            "shop\n/evil",
            "\nshop",
            "shop\t",
            "sh\top",
            "shop ",
            " shop",
        ] {
            let mut folder = bash("ls");
            folder["cwd"] = json!(name);
            let mut agent = bash("ls");
            (agent["agent_id"], agent["agent_type"]) = (json!("a1"), json!(name));
            let field = hook("T", json!({name: 1}));
            for h in [folder, agent, field, hook(name, json!({}))] {
                let p = shown(&h, "p", 0).unwrap();
                assert_eq!(
                    (p.allowable, p.gap),
                    (false, Some(PromptGap::Unseen)),
                    "{h}"
                );
            }
        }
        let mut h = bash("ls\n\tx ");
        h["cwd"] = json!("/w/my shop");
        assert!(shown(&h, "p", 0).unwrap().allowable, "a text shows them");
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

    /// It is drawn on what is before it, or not at all.
    #[test]
    fn a_character_that_joins_something_plain_is_named() {
        let of = |text: &str, json: bool| -> Vec<(usize, char)> {
            odd(text, json)
                .into_iter()
                .map(|o| (o.at, o.char))
                .collect()
        };
        for c in [
            '\u{301}', '\u{338}', '\u{1161}', '\u{11a8}', '\u{903}', '\u{20dd}', '\u{ff9e}',
        ] {
            assert!(joins(c), "{c:?}");
            for (text, at) in [
                (format!("ls {c} x"), 3),
                (format!("{c}ls"), 0),
                (format!("ls\n{c}"), 3),
                (format!("ls\t{c} x"), 3),
                (format!("a{c}b"), 1),
                (format!("ls ({c}) 好"), 4),
            ] {
                assert_eq!(of(&text, false), [(at, c)], "{text:?}");
                let p = shown(&bash(&text), "p", 0).unwrap();
                assert!(p.allowable && p.hints == [HINT_ODD], "{text:?}");
            }
            // One on another, and in a text within JSON.
            assert_eq!(of(&format!("- {c}{c}"), false), [(2, c), (3, c)]);
            assert_eq!(of(&format!("[\"{c}\"]"), true), [(2, c)]);
            assert_eq!(of(&format!("[\"\\n{c}\"]"), true), [(4, c)]);
        }
        // What a word of its language is written with.
        for word in ["हिन्दी", "각", "が", "👍🏽", "你好", "für"] {
            let joined = of(word, false).iter().any(|(_, c)| joins(*c));
            assert!(!joined, "{word}");
        }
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
        let far = format!("ls{}; rm x", " ".repeat(40));
        let long = format!("{far}{}", "x".repeat(MAX_SHOWN));
        let odd_far = format!("ls {} r\u{435}2", "x".repeat(MAX_SHOWN));
        for (command, hints) in [
            ("ls\n\n\n\nrm x", &[HINT_BLANK_RUN][..]),
            ("ls\n \n\t\n \nrm x", &[HINT_BLANK_RUN]),
            (&far, &[HINT_BLANK_RUN]),
            ("ls\t\t\t\t\t; rm x", &[HINT_BLANK_RUN]),
            // The part that is cut off, too.
            (&long, &[HINT_BLANK_RUN]),
            (&odd_far, &[HINT_ODD]),
            ("curl p\u{430}ypal.com", &[HINT_ODD]),
            ("ls \u{3b1}b\n\n\n\n", &[HINT_BLANK_RUN, HINT_ODD]),
            ("ls\n\n\nrm x", &[]),
            ("if a:\n                        b", &[]),
            ("git commit -m 'Привет, мир' # 你好 -- ok", &[]),
        ] {
            let p = shown(&bash(command), "p", 0).unwrap();
            assert_eq!(p.hints, hints, "{command:.60?}");
        }
        // Wherever it is.
        for h in [
            hook("T", json!({"p\u{430}th": 1})),
            hook("mcp__\u{430}cme__x", json!({})),
            hook("T", json!({"a": [{"b": "p\u{430}th"}]})),
        ] {
            let p = shown(&h, "p", 0).unwrap();
            assert_eq!(p.hints, [HINT_ODD], "{h}");
            assert!(p.allowable, "a hint is no gap");
        }
    }

    #[test]
    fn each_character_that_may_only_look_like_another_is_named() {
        let of =
            |text: &str, json: bool| -> String { odd(text, json).iter().map(|o| o.char).collect() };
        for (text, want) in [
            ("ls r\u{435}2", "\u{435}"),
            // One script by itself, but in a path, an option, an assignment.
            ("cat /\u{430}/\u{431}", "\u{430}\u{431}"),
            ("cat ~\u{430}", "\u{430}"),
            ("x -\u{430}", "\u{430}"),
            ("x --m=\u{430}", "\u{430}"),
            // Full-width letters, look-alike signs, quotes that are none to a shell.
            ("ls \u{ff41}b", "\u{ff41}"),
            ("ls a\u{2215}b\u{2044}c", "\u{2215}\u{2044}"),
            ("rm \u{201c}a b\u{201d}", "\u{201c}\u{201d}"),
            ("git push \u{2014}force", "\u{2014}"),
            ("x \u{2212}rf", "\u{2212}"),
            // Every one: which are meant is for the owner to say.
            ("f\u{fc}r", "\u{fc}"),
            ("a\u{301}", "\u{301}"),
            // After a quote or bracket a word begins as well.
            ("x '-\u{430}'", "\u{430}"),
            ("x \"--\u{430}\"", "\u{430}"),
            ("x (-\u{430})", "\u{430}"),
            // Signs that mean something to a shell or in a path.
            ("rm *.\u{430}", "\u{430}"),
            ("x >\u{430}", "\u{430}"),
            ("rm .\u{430}", "\u{430}"),
            ("x @\u{430}", "\u{430}"),
            ("git push o :\u{430}", "\u{430}"),
            ("\u{430}|\u{431}", "\u{430}\u{431}"),
            ("Привет, мир. как-то \u{201c}так\u{201d} 你好 🙂", ""),
            ("'Привет' (мир), \"да\"! [нет]? и т.д.; вот:", ""),
            ("plain -x /a/b $c ~/d", ""),
            ("", ""),
        ] {
            assert_eq!(of(text, false), want, "{text}");
            // The same in a list, whose own signs belong to no word.
            let list = json!([text, {"k": text}]).to_string();
            assert_eq!(of(&list, true), want.repeat(2), "{list}");
        }
        for text in [
            "\n\u{430}",
            "a\n\u{430}",
            "a\t\u{430}",
            "\u{1}\u{430}",
            "a\"\u{430}",
        ] {
            let list = json!({"k": text}).to_string();
            let same = of(text, false);
            assert_eq!(of(&list, true), same, "{list}");
        }
        let list = json!(["C:\\\u{430}", 5, "\u{431}"]).to_string();
        assert_eq!(of(&list, true), "\u{430}");

        // Where it is, in what is shown.
        let h = hook(
            "T",
            json!({"a": "é/x\n🙂 r\u{435}2", "b": ["\n\u{435}", "r\u{435}"]}),
        );
        let p = shown(&h, "p", 0).unwrap();
        for f in &p.input {
            assert!(!f.odd.is_empty());
            for o in &f.odd {
                assert_eq!(f.text.chars().nth(o.at), Some(o.char), "{f:?}", f = f.text);
            }
        }
        assert_eq!(p.input[0].odd.len(), 2);
        assert_eq!(p.input[1].odd.len(), 1, "{}", p.input[1].text);
        let v = serde_json::to_value(&p.input[0]).unwrap();
        assert_eq!(v["odd"][1], json!({"at": 7, "char": "\u{435}"}));
        // Not what hides a credential.
        let p = shown(&bash("API_KEY=FAKE123456 r\u{435}"), "p", 0).unwrap();
        let named: Vec<_> = p.input[0].odd.iter().map(|o| o.char).collect();
        assert_eq!(
            (p.gap, &named[..]),
            (Some(PromptGap::Hidden), &['\u{435}'][..])
        );
    }

    #[test]
    fn it_is_said_when_more_than_what_is_named_may_look_like_another() {
        for (text, listed, more) in [
            ("é1 ".repeat(MAX_ODD), MAX_ODD, false),
            ("é1 ".repeat(MAX_ODD + 1), MAX_ODD, true),
            (format!("a{}", "é".repeat(MAX_ODD * 2)), MAX_ODD, true),
            // In what is masked, or cut off.
            ("API_KEY='FAKE\u{435}123456' r\u{435}".into(), 1, true),
            (format!("{} r\u{435}2", "x".repeat(MAX_SHOWN)), 0, true),
            ("API_KEY=FAKE123456 r\u{435}".into(), 1, false),
            ("ls".into(), 0, false),
        ] {
            let p = shown(&bash(&text), "p", 0).unwrap();
            let f = &p.input[0];
            assert_eq!((f.odd.len(), f.odd_more), (listed, more), "{text:.40}");
        }
        let v = serde_json::to_value(shown(&bash("ls"), "p", 0).unwrap()).unwrap();
        for k in ["odd_in", "hints", "asked_before"] {
            assert!(v.get(k).is_none(), "{k}");
        }
        for k in ["odd", "odd_more", "odd_name", "deletes"] {
            assert!(v["input"][0].get(k).is_none(), "{k}");
        }
    }

    #[test]
    fn it_is_said_which_part_has_such_a_character() {
        let mut h = hook("T\u{435}", json!({"p\u{430}th": "x", "b": "x"}));
        let p = shown(&h, "p", 0).unwrap();
        assert_eq!(p.odd_in, ["tool"]);
        let names: Vec<_> = p.input.iter().map(|f| f.odd_name).collect();
        assert_eq!(
            (names, p.hints),
            (vec![true, false], vec![HINT_ODD.to_owned()])
        );
        h["cwd"] = json!("/w/sh\u{43e}p");
        h["agent_id"] = json!("a1");
        assert_eq!(shown(&h, "p", 0).unwrap().odd_in, ["tool", "cwd"]);
        h["agent_type"] = json!("general-purp\u{43e}se");
        assert_eq!(shown(&h, "p", 0).unwrap().odd_in, ["tool", "cwd", "agent"]);
    }

    #[test]
    fn lines_that_delete_are_named() {
        for command in [
            "rm x",
            "/bin/rm -rf x",
            "\\rm x",
            "sudo rm x",
            "find . -name x -exec rm {} +",
            "find . -delete",
            "ls | xargs rm",
            "echo $(rm x)",
            "sh -c 'rm -rf x'",
            "true && rmdir x",
            "if x; then rm y; fi",
            "git clean -fdx",
            "git reset --hard HEAD~1",
            "git push --force-with-lease",
            "git push -f",
            "git push -uf origin x",
            "git push origin +main",
            "git push origin :old",
            "git push origin --delete old",
            "git -C /w -c a=b push 2>&1 -f",
            "git branch -D x",
            "git checkout -- .",
            "git restore x",
            "git stash drop",
            "git worktree remove x",
            "git rm x",
            "rsync -a --delete a/ b/",
            "dd if=a of=/dev/disk4",
            "mkfs.ext4 /dev/sda",
            "shred x",
            "kubectl -n shop delete pod x",
            "gh repo delete x",
            "docker system prune",
            "terraform destroy",
            "aws s3 rm s3://x",
            "curl -X DELETE https://x",
            "sqlite3 a.db 'DROP TABLE x'",
            "psql -c \"delete from x\"",
        ] {
            assert_eq!(deletes(command), [1], "{command}");
        }
        for command in [
            "",
            "ls -la",
            "# rm x",
            "npm run rmdirs",
            "docker run --rm x",
            "git push origin main",
            "git push -u origin feat",
            "git commit -m 'restore and clean the cards'",
            "git checkout -b x",
            "git stash",
            "git branch",
            "git fetch --prune",
            "gh pr create --title 'remove the cards'",
            "grep -rf x",
            "./gradlew :app:testDebugUnitTest --tests '*CardTest*'",
        ] {
            assert_eq!(deletes(command), [0; 0], "{command}");
        }
        // Each line by its number, also where a command goes on.
        let script =
            "ls\n# rm\nrm a\n\ngit push \\\n  origin \\\n  --force\nls \\\n  && rm b; rm c\nls";
        assert_eq!(deletes(script), [3, 5, 7, 9]);
        // Of a command alone, and never a line that isn't there.
        let of = |input: Value| shown(&hook("Bash", input), "p", 0).unwrap().input[0].clone();
        assert_eq!(of(json!({"command": script})).deletes, [3, 5, 7, 9]);
        assert_eq!(of(json!({"content": script})).deletes, [0; 0]);
        let cut = of(json!({"command": format!("{}\nrm x", "x".repeat(MAX_SHOWN))}));
        assert_eq!((cut.lines, cut.deletes.len()), (1, 0));
    }

    #[test]
    fn a_view_can_tell_how_much_there_is_to_read() {
        let long = "é".repeat(MAX_SHOWN);
        let h = hook(
            "T",
            json!({"a": "é\nb\n", "b": "", "c": ["x\ny"], "d": long}),
        );
        let p = shown(&h, "p", 0).unwrap();
        let of: Vec<_> = p.input.iter().map(|f| (f.length, f.lines)).collect();
        assert_eq!(of[..3], [(4, 3), (0, 1), (8, 1)]);
        // Of what is shown, where that is cut.
        assert_eq!(p.gap, Some(PromptGap::Cut));
        assert_eq!(of[3], (p.input[3].text.chars().count(), 1));
        assert!(of[3].0 < MAX_SHOWN);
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
            words: None,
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
