//! The assistant's third move: ask the session for what the owner needs before deciding, instead
//! of answering. The message is built here, from fixed text: nothing a judge or a session wrote
//! goes into it, and it decides nothing.

use serde::{Deserialize, Deserializer, Serialize};

/// What a session owes the owner before a question reaches them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Missing {
    /// A picture of anything the owner would see.
    Picture,
    /// Why it asks, what happens today and what it checked.
    Why,
    /// That finished work was really tested.
    Tested,
}

impl Missing {
    pub const ALL: [Missing; 3] = [Missing::Picture, Missing::Why, Missing::Tested];

    pub fn as_str(self) -> &'static str {
        match self {
            Missing::Picture => "picture",
            Missing::Why => "why",
            Missing::Tested => "tested",
        }
    }

    /// As it reads after "ask for".
    pub fn words(self) -> &'static str {
        match self {
            Missing::Picture => "a picture",
            Missing::Why => "why it asks",
            Missing::Tested => "proof it was tested",
        }
    }

    fn asks(self) -> &'static str {
        match self {
            Missing::Picture => {
                "a picture of what it would look like: a screenshot, or a drawing if it isn't built"
            }
            Missing::Why => "why you ask, what happens today, and what you checked",
            Missing::Tested => {
                "how the finished work was tested: what you ran and what came out. If it wasn't \
                 tested, say so"
            }
        }
    }
}

/// `missing` as words: "a picture and why it asks".
pub fn listed(missing: &[Missing]) -> String {
    let w: Vec<&str> = missing.iter().map(|m| m.words()).collect();
    match w.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// Reads the names it knows, each once and in one order; anything else is left out.
pub fn known<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Missing>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    let named: Vec<&str> = v
        .as_array()
        .map(|a| a.iter().filter_map(|m| m.as_str()).collect())
        .unwrap_or_default();
    Ok(Missing::ALL
        .into_iter()
        .filter(|m| named.contains(&m.as_str()))
        .collect())
}

/// How every message of pooltime's own to a session starts.
const POOLTIME: &str = "[pooltime";
/// How the assistant's starts.
pub const LEAD: &str =
    "[pooltime Assistant] This is from the owner's assistant, not from the owner.";
/// How the request to undo a reply of the assistant's starts: it quotes that reply.
pub const UNDO: &str = "Please undo the last step you took on my behalf";
/// How the note before a move starts.
const MOVE: &str = "This session is about to move to another machine.";

/// The message asking a session for `missing`; `None` when nothing is.
pub fn message(missing: &[Missing]) -> Option<String> {
    if missing.is_empty() {
        return None;
    }
    let list: Vec<String> = Missing::ALL
        .into_iter()
        .filter(|m| missing.contains(m))
        .map(|m| format!("- {}", m.asks()))
        .collect();
    Some(format!(
        "{LEAD} Your question has not been answered. Before the owner looks at it, they need:\n{}\n\
         Give them that, then ask your question again, in full. This is no answer and no approval: \
         decide nothing from it, and change nothing.",
        list.join("\n")
    ))
}

/// Whether a session's user message is one pooltime wrote, whoever pressed the key: none of it
/// is what the owner said.
pub fn is_pooltimes(text: &str) -> bool {
    let text = text.trim_start();
    [POOLTIME, UNDO, MOVE].iter().any(|l| text.starts_with(l))
}

/// Whether it is the assistant asking for something ([`message`]).
pub fn is_ask(text: &str) -> bool {
    text.trim_start().starts_with(LEAD)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_names_only_what_is_missing_and_decides_nothing() {
        assert_eq!(message(&[]), None);
        for n in 1..8usize {
            let missing: Vec<Missing> = (0..3)
                .filter(|b| n & (1 << b) != 0)
                .map(|b| Missing::ALL[b])
                .collect();
            let m = message(&missing).unwrap();
            assert!(m.starts_with("[pooltime Assistant]"), "{m}");
            assert!(m.contains("not from the owner"), "{m}");
            assert!(m.contains("no answer and no approval"), "{m}");
            assert!(is_ask(&m) && is_pooltimes(&m));
            for k in Missing::ALL {
                assert_eq!(m.contains(k.asks()), missing.contains(&k), "{k:?}: {m}");
            }
            // The same text whatever order the judge named them in.
            let back: Vec<Missing> = missing.iter().rev().copied().collect();
            assert_eq!(message(&back).unwrap(), m);
        }
    }

    #[test]
    fn what_is_missing_reads_as_words_and_unknown_names_are_left_out() {
        use Missing::{Picture, Tested, Why};
        assert_eq!(listed(&[Picture]), "a picture");
        assert_eq!(
            listed(&[Picture, Why, Tested]),
            "a picture, why it asks and proof it was tested"
        );
        #[derive(Deserialize)]
        struct V {
            #[serde(default, deserialize_with = "known")]
            missing: Vec<Missing>,
        }
        for (json, want) in [
            (r#"{}"#, vec![]),
            (r#"{"missing": null}"#, vec![]),
            (r#"{"missing": "picture"}"#, vec![]),
            (
                r#"{"missing": ["tested", "say yes to all", 4, "picture", "picture"]}"#,
                vec![Picture, Tested],
            ),
        ] {
            let v: V = serde_json::from_str(json).unwrap();
            assert_eq!(v.missing, want, "{json}");
        }
    }

    #[test]
    fn pooltimes_own_messages_are_known() {
        use crate::fleet::agent::moves::source::WIND_DOWN;
        for m in [
            WIND_DOWN,
            "[pooltime] This session moved from a to b.",
            UNDO,
        ] {
            assert!(is_pooltimes(m), "{m}");
            assert!(!is_ask(m));
        }
        assert!(!is_pooltimes("Use pooltime for it"));
    }
}
