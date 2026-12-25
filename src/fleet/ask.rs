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
    /// A link to what it says is there to look at. Found by code, never named by a judge.
    Link,
    /// What exactly the owner is to do, with each value. Found by code as well.
    Steps,
}

impl Missing {
    pub const ALL: [Missing; 5] = [
        Missing::Picture,
        Missing::Why,
        Missing::Tested,
        Missing::Link,
        Missing::Steps,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Missing::Picture => "picture",
            Missing::Why => "why",
            Missing::Tested => "tested",
            Missing::Link => "link",
            Missing::Steps => "steps",
        }
    }

    /// Whether a judge says that it is missing, and the assistant may ask for it by itself. The
    /// others are found by code, and only the owner asks for them.
    pub fn judged(self) -> bool {
        !matches!(self, Missing::Link | Missing::Steps)
    }

    /// As it reads after "ask for".
    pub fn words(self) -> &'static str {
        match self {
            Missing::Picture => "a picture",
            Missing::Why => "the reason",
            Missing::Tested => "proof of testing",
            Missing::Link => "the link",
            Missing::Steps => "the steps",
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
            Missing::Link => {
                "what you want them to look at, each thing as a markdown link with its name: a web \
                 address, or the full path of a file that is there now (a picture, an html page, a \
                 pdf or an md file). They may read you on another machine"
            }
            Missing::Steps => {
                "what exactly they have to do, step by step: where (with the link), what to change \
                 there and each value to enter, written out here and not only named by an issue or a \
                 document"
            }
        }
    }
}

/// `missing` as words: "a picture and the reason".
pub fn listed(missing: &[Missing]) -> String {
    let w: Vec<&str> = missing.iter().map(|m| m.words()).collect();
    match w.as_slice() {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The same where there is room for one: "a picture", "2 things".
pub fn short(missing: &[Missing]) -> String {
    match missing {
        [_, _, ..] => format!("{} things", missing.len()),
        _ => listed(missing),
    }
}

/// Why a session is not asked. The server sends it as a code with its refusal, and on an item that
/// can't be asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// A dialog or permission prompt is open there: a message would count as its answer.
    Dialog,
    /// It was asked once already.
    Asked,
    /// The question is no longer the one the item is about, or the item is resolved.
    MovedOn,
    /// The assistant is off for it.
    Off,
    /// It is open in a terminal.
    Attached,
    /// The owner drives it.
    Driving,
    /// Its machine or the session could not be reached.
    Unreachable,
    /// Something else is on its way to it for the same item.
    Busy,
    /// It works again, on something of its own.
    Working,
    /// It can't be, and nobody noted why.
    Other,
}

impl Refusal {
    pub const ALL: [Refusal; 10] = [
        Refusal::Dialog,
        Refusal::Asked,
        Refusal::MovedOn,
        Refusal::Off,
        Refusal::Attached,
        Refusal::Driving,
        Refusal::Unreachable,
        Refusal::Busy,
        Refusal::Working,
        Refusal::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::Dialog => "dialog",
            Refusal::Asked => "asked",
            Refusal::MovedOn => "moved_on",
            Refusal::Off => "off",
            Refusal::Attached => "attached",
            Refusal::Driving => "driving",
            Refusal::Unreachable => "unreachable",
            Refusal::Busy => "busy",
            Refusal::Working => "working",
            Refusal::Other => "other",
        }
    }

    pub fn from_code(code: &str) -> Option<Refusal> {
        Refusal::ALL.into_iter().find(|r| r.as_str() == code)
    }

    /// Whether asking about the same question again would be refused the same way.
    pub fn lasts(self) -> bool {
        matches!(self, Refusal::Dialog | Refusal::Asked)
    }
}

/// Whether a session can be asked, and why not where that is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Askable {
    Yes,
    No(Option<Refusal>),
}

/// Reads a [`Refusal`]; one it doesn't know is none.
pub fn known_why<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Refusal>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_str().and_then(Refusal::from_code))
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

/// How each of pooltime's own notes to a session starts.
const NOTES: &[&str] = &[
    "[pooltime] This session moved from ",
    "[pooltime] The move to ",
    "[pooltime] Your schedules did not come back",
    "[pooltime] This automatic notice is from pooltime",
    "[pooltime] message to ",
    UNDO,
    MOVE,
];

/// Whether `text` is one of pooltime's notes to a session. Closer than [`is_pooltimes`]: an owner
/// may well start a message with "[pooltime]" of their own.
pub fn is_note(text: &str) -> bool {
    let text = text.trim_start();
    NOTES.iter().any(|l| text.starts_with(l))
}

/// Whether it is the assistant asking for something ([`message`]).
pub fn is_ask(text: &str) -> bool {
    text.trim_start().starts_with(LEAD)
}

/// What the assistant's message `text` asks for; `None` for any other text.
pub fn asked_for(text: &str) -> Option<Vec<Missing>> {
    is_ask(text).then(|| {
        let named = Missing::ALL.into_iter();
        named.filter(|m| text.contains(m.asks())).collect()
    })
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
            assert_eq!(asked_for(&m), Some(missing.clone()));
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
            "a picture, the reason and proof of testing"
        );
        assert_eq!(short(&[Tested]), "proof of testing");
        assert_eq!(short(&[Picture, Why]), "2 things");
        assert_eq!(asked_for("a picture"), None);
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
    fn a_refusal_is_known_by_its_code_and_an_unknown_one_is_none() {
        for r in Refusal::ALL {
            assert_eq!(Refusal::from_code(r.as_str()), Some(r));
            assert_eq!(serde_json::json!(r), r.as_str());
        }
        assert_eq!(Refusal::from_code("later"), None);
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

    #[test]
    fn every_note_pooltime_writes_is_known_and_the_owners_words_are_not() {
        let mut found = 0;
        for source in [
            include_str!("agent/moves/source.rs"),
            include_str!("agent/moves/target.rs"),
            include_str!("agent/peers.rs"),
        ] {
            let code = source.split("mod tests").next().unwrap();
            for rest in code.split("\"[pooltime] ").skip(1) {
                if rest.starts_with('"') {
                    continue;
                }
                found += 1;
                assert!(is_note(&format!("[pooltime] {rest}")), "{rest:.60}");
            }
        }
        assert!(found >= 5, "{found}");
        for own in [
            "[pooltime] is broken again",
            "[pooltime] messages do not arrive",
        ] {
            assert!(!is_note(own), "{own}");
        }
    }
}
