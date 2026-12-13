//! Rewinding a session as the fleet sends it: the earlier prompts a session can be rewound to
//! ([`RewindPoints`]), and what a rewind did ([`RewindOutcome`]). The agent builds these from
//! Claude Code's transcript and file history (`claude::rewind`), so views never read those.
//! Design: `docs/superpowers/specs/2026-12-13-session-rewind-design.md`.

use serde::{Deserialize, Serialize};

/// Longest prompt preview in a [`RewindPoint`], in characters.
pub const MAX_PREVIEW: usize = 300;
/// Longest prompt text in a [`RewindOutcome`], in bytes.
pub const MAX_PROMPT: usize = 64 * 1024;
/// Most files listed per point or outcome (a restore itself is not limited).
pub const MAX_FILES: usize = 200;

/// What a rewind puts back, as in Claude Code's own rewind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewindMode {
    /// The conversation: the session continues from just before the prompt.
    Conversation,
    /// The files Claude Code changed since the prompt; the conversation stays.
    Code,
    Both,
}

impl RewindMode {
    pub fn conversation(self) -> bool {
        matches!(self, RewindMode::Conversation | RewindMode::Both)
    }

    pub fn code(self) -> bool {
        matches!(self, RewindMode::Code | RewindMode::Both)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RewindMode::Conversation => "conversation",
            RewindMode::Code => "code",
            RewindMode::Both => "both",
        }
    }
}

/// One prompt of the session's live conversation that it can be rewound to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RewindPoint {
    /// The prompt's row uuid: what a rewind names.
    pub uuid: String,
    /// When it was sent (ISO 8601, as Claude Code wrote it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Its text, redacted, at most [`MAX_PREVIEW`] characters.
    pub text: String,
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
    /// Images pasted with it (not sent).
    #[serde(skip_serializing_if = "is_zero")]
    pub images: u32,
    /// Files a code restore to this point would overwrite or delete, relative to the session's
    /// folder (at most [`MAX_FILES`]).
    pub files: Vec<String>,
    /// The conversation can be rewound to here; when not, `conversation_unavailable` says why
    /// (the session's first prompt, or one from before a compaction).
    pub conversation: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_unavailable: Option<String>,
    /// The code can be restored to here; when not, `code_unavailable` says why.
    pub code: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_unavailable: Option<String>,
    /// Of `files`, those a safety ref would not hold: outside the session's git checkout (all
    /// of them when there is none).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub uncovered: Vec<String>,
}

/// `GET /fleet/v1/sessions/{id}/rewind-points`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RewindPoints {
    pub session_id: String,
    /// Rewinding works on this machine; when not, `unsupported` says why (for the user).
    pub supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<String>,
    /// The machine's Claude Code version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cc_version: Option<String>,
    /// A turn is running: a rewind is refused unless forced (it stops the turn).
    pub busy: bool,
    /// Oldest first.
    pub points: Vec<RewindPoint>,
}

/// `POST /fleet/v1/sessions/{id}/rewind`'s body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RewindRequest {
    pub message_uuid: String,
    pub mode: RewindMode,
    /// Rewind even while a turn runs (it is stopped).
    #[serde(default)]
    pub force: bool,
    /// Only say what would happen.
    #[serde(default)]
    pub dry_run: bool,
}

/// What a rewind did (or, with `dry_run`, would do).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RewindOutcome {
    pub mode: RewindMode,
    pub message_uuid: String,
    /// The chosen prompt's text, redacted, at most [`MAX_PROMPT`] bytes: for the composer.
    pub prompt: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub prompt_truncated: bool,
    /// Files put back to their content at the prompt.
    #[serde(default)]
    pub restore: Vec<String>,
    /// Files deleted because they did not exist at the prompt.
    #[serde(default)]
    pub delete: Vec<String>,
    /// Of `restore` and `delete`, those the safety ref does not hold (outside the git
    /// checkout, or all of them when there is none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uncovered: Vec<String>,
    /// The ref keeping the work tree as it was before the restore (a git checkout with changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_commit: Option<String>,
    /// The session was running and has been started again (it comes back idle at the cut).
    #[serde(default)]
    pub restarted: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub dry_run: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_and_modes_read_as_documented() {
        let r: RewindRequest =
            serde_json::from_value(json!({"message_uuid": "u", "mode": "both"})).unwrap();
        assert_eq!(r.mode, RewindMode::Both);
        assert!(!r.force && !r.dry_run);
        assert!(r.mode.code() && r.mode.conversation());
        assert!(!RewindMode::Code.conversation() && !RewindMode::Conversation.code());
        assert!(serde_json::from_value::<RewindRequest>(
            json!({"message_uuid": "u", "mode": "all"})
        )
        .is_err());
    }

    #[test]
    fn points_leave_out_empty_fields() {
        let p = RewindPoint {
            uuid: "u".into(),
            text: "fix it".into(),
            conversation: true,
            code: true,
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            json!({"uuid": "u", "text": "fix it", "files": [], "conversation": true, "code": true})
        );
    }
}
