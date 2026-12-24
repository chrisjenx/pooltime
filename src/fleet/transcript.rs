//! A session's transcript as the fleet sends it: a small, stable shape the agent builds from
//! Claude Code's internal JSONL (`claude::transcript`), so views never parse that format.
//!
//! Positions are byte offsets in the session's JSONL file: `before` pages back, `after` resumes.
//! Subagent entries come from their own files and carry `agent_id`; their offsets are not
//! comparable with the main file's.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Entries in a page unless the caller asks for fewer (or more, up to [`MAX_PAGE`]).
pub const DEFAULT_PAGE: u32 = 60;
pub const MAX_PAGE: u32 = 200;

/// One user or assistant message, or a compaction (role `system`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptEntry {
    /// Byte offset of the entry's line in its file.
    pub offset: u64,
    pub uuid: String,
    /// ISO 8601, as Claude Code wrote it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// `user`, `assistant`, or `system` (only for a [`Self::compact`] entry).
    pub role: String,
    /// The subagent whose transcript this entry is from; `None` for the session itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub blocks: Vec<Block>,
    /// Where Claude Code says the row came from (its `origin.kind`, such as `task-notification`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Claude Code's `promptSource` for the row, when it names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_source: Option<String>,
    /// A row Claude Code marks as meta (not typed by the user) that is still sent: only task
    /// notifications, which tell a view a background task has finished.
    #[serde(skip_serializing_if = "is_false")]
    pub meta: bool,
    /// A message the user sent while Claude was working: Claude Code queued it and handed it to
    /// Claude in the middle of the turn (with a tool result), not as a turn of its own.
    #[serde(skip_serializing_if = "is_false")]
    pub queued: bool,
    /// The summary Claude Code wrote of the conversation before a compaction (a user row, but
    /// not the user's words).
    #[serde(skip_serializing_if = "is_false")]
    pub compact_summary: bool,
    /// A compaction (`/compact` or automatic): an entry with role `system` and no blocks, where
    /// the conversation was compacted. Its summary follows as a [`Self::compact_summary`] entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact: Option<Compaction>,
    /// A user message the assistant sent (one of its replies), not the owner: the server tags it
    /// on pages it serves, from the assistant's own records of what it sent.
    #[serde(skip_serializing_if = "is_false")]
    pub by_assistant: bool,
}

/// Who a user row is from ([`TranscriptEntry::author`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Author {
    /// A message of the owner's: typed there, or sent from a view.
    Person,
    /// The assistant.
    Assistant,
    /// Another of pooltime's own messages: a note about a move, an undo.
    Pooltime,
    /// Claude Code's news of a background task.
    Task,
    /// Another session or agent.
    Peer,
    /// Anything else Claude Code put in.
    Other,
}

impl TranscriptEntry {
    /// Whether it is a message to the session itself that Claude Code does not mark as its own:
    /// no subagent's, no meta row, no summary of a compaction, nothing with another origin.
    pub fn is_prompt(&self) -> bool {
        self.role == "user"
            && self.agent_id.is_none()
            && !self.meta
            && !self.compact_summary
            && self.origin.as_deref().is_none_or(|o| o == "human")
            && self.blocks.iter().any(|b| matches!(b, Block::Text { .. }))
    }

    /// Who the user row of this `text` is from. Rows of older versions name no origin, and a
    /// delivered one may say `human`: their text says it then.
    pub fn author(&self, text: &str) -> Author {
        let text = text.trim_start();
        let origin = self.origin.as_deref();
        if self.by_assistant || crate::fleet::ask::is_ask(text) {
            Author::Assistant
        } else if origin == Some("task-notification") || text.starts_with("<task-notification>") {
            Author::Task
        } else if matches!(origin, Some("peer" | "coordinator"))
            || PEER_TAGS.iter().any(|t| text.starts_with(t))
        {
            Author::Peer
        } else if crate::fleet::ask::is_pooltimes(text) {
            Author::Pooltime
        } else if self.is_prompt()
            && !crate::fleet::claude::chain::NOT_TYPED
                .iter()
                .any(|t| text.starts_with(t))
        {
            Author::Person
        } else {
            Author::Other
        }
    }
}

/// `text` without the `<system-reminder>`s it starts with.
pub fn without_reminders(text: &str) -> &str {
    let mut text = text.trim();
    while let Some(rest) = text.strip_prefix("<system-reminder>") {
        // One cut short takes all of it.
        let end = "</system-reminder>";
        text = rest
            .find(end)
            .map_or("", |i| rest[i + end.len()..].trim_start());
    }
    text
}

/// What `text` has in its first `<tag>`, if anything.
fn in_tag<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let rest = text.split_once(&format!("<{tag}>"))?.1;
    let inner = rest.split_once(&format!("</{tag}>"))?.0.trim();
    (!inner.is_empty()).then_some(inner)
}

/// A slash command as it was typed, from the tags Claude Code keeps it in; `None` for other text.
pub fn slash_command(text: &str) -> Option<String> {
    let text = text.trim_start();
    if !text.starts_with("<command-message>") && !text.starts_with("<command-name>") {
        return None;
    }
    let name = in_tag(text, "command-name")?;
    Some(match in_tag(text, "command-args") {
        Some(args) => format!("{name} {args}"),
        None => name.to_owned(),
    })
}

/// What a task notification says, in Claude Code's words.
pub fn task_news(text: &str) -> Option<String> {
    in_tag(text, "summary").map(unescaped)
}

/// What another session or agent wrote, after its name where that is given.
pub fn peer_words(text: &str) -> String {
    let text = text.trim();
    let tagged = PEER_TAGS.iter().any(|t| text.starts_with(t));
    let Some((head, body)) = text.split_once('>').filter(|_| tagged) else {
        return text.to_owned();
    };
    let body = body.rsplit_once("</").map_or(body, |(b, _)| b).trim();
    let name = head
        .split_once(" from-name=\"")
        .and_then(|(_, r)| r.split_once('"'))
        .map(|(n, _)| n.trim())
        .filter(|n| !n.is_empty());
    match name {
        Some(n) => unescaped(&format!("{n}: {body}")),
        None => unescaped(body),
    }
}

fn unescaped(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// How the messages of other sessions and agents start.
const PEER_TAGS: &[&str] = &[
    "<cross-session-message",
    "<teammate-message",
    "<agent-message",
];

/// What Claude Code recorded about a compaction.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Compaction {
    /// `auto` or `manual`, when it says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    /// The conversation's size in tokens before and after.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_tokens: Option<u64>,
}

/// A piece of a message. Strings are redacted and capped by the agent (`truncated` says so).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    ToolResult {
        tool_use_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        is_error: bool,
        /// Images in the result (not sent; their count).
        #[serde(default, skip_serializing_if = "is_zero")]
        images: u32,
        /// The subagent an `Agent`/`Task` call ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        truncated: bool,
    },
    /// An image the user pasted (not sent).
    Image {
        #[serde(default)]
        media_type: String,
    },
    #[serde(other)]
    Unknown,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A run of entries in file order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptPage {
    pub entries: Vec<TranscriptEntry>,
    /// Where an older page ends; `None` when this page reaches the start of the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
    /// Where the next newer entries start (resume from here).
    pub after: u64,
    /// More entries follow `after` already (a forward page hit its limit).
    #[serde(skip_serializing_if = "is_false")]
    pub more: bool,
    /// The file is shorter than the `after` asked for (rewritten): this page starts over at 0.
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
    /// The subagent file this page is from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// What an agent posts while a view watches a session: new entries of the session (`after` is
/// the main file's new end) and of its subagents.
///
/// With `reset`, the session's conversation was rewound (or its file rewritten) past what the
/// view has: `entries` are the newest page and replace everything the view shows, `before`
/// pages back from them. The server sends such a push to views as a `history` event (a
/// [`TranscriptPage`] with `reset`), which views already treat as "start over".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptPush {
    pub entries: Vec<TranscriptEntry>,
    pub after: u64,
    #[serde(skip_serializing_if = "is_false")]
    pub reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn blocks_are_tagged_and_unknown_kinds_survive() {
        let b = Block::ToolResult {
            tool_use_id: "t1".into(),
            text: "ok".into(),
            is_error: false,
            images: 0,
            agent_id: None,
            truncated: false,
        };
        assert_eq!(
            serde_json::to_value(&b).unwrap(),
            json!({"type": "tool_result", "tool_use_id": "t1", "text": "ok"})
        );
        let unknown: Block = serde_json::from_value(json!({"type": "hologram", "x": 1})).unwrap();
        assert_eq!(unknown, Block::Unknown);
    }

    #[test]
    fn page_round_trips_with_defaults() {
        let p: TranscriptPage = serde_json::from_value(json!({"after": 10})).unwrap();
        assert_eq!(p.after, 10);
        assert!(p.entries.is_empty() && p.before.is_none() && !p.more && !p.reset);
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v, json!({"entries": [], "after": 10}));
    }

    #[test]
    fn origin_prompt_source_and_meta_are_sent_only_when_set() {
        let mut e = TranscriptEntry {
            uuid: "u".into(),
            role: "user".into(),
            ..Default::default()
        };
        let v = serde_json::to_value(&e).unwrap();
        for k in ["origin", "prompt_source", "meta"] {
            assert!(v.get(k).is_none(), "{k} was sent");
        }
        e.origin = Some("task-notification".into());
        e.prompt_source = Some("sdk".into());
        e.meta = true;
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["origin"], "task-notification");
        assert_eq!(v["prompt_source"], "sdk");
        assert_eq!(v["meta"], true);
        let back: TranscriptEntry = serde_json::from_value(v).unwrap();
        assert_eq!(back, e);
    }
}
