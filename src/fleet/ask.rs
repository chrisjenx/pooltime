//! How the messages start that pooltime itself writes to a session: none of them is what its owner
//! said.

/// How every message of pooltime's own to a session starts.
const POOLTIME: &str = "[pooltime";
/// How those of the removed Assistant start, asking a session for something: older transcripts have
/// them, and an older server still sends them.
pub const LEAD: &str =
    "[pooltime Assistant] This is from the owner's assistant, not from the owner.";
/// How its request to undo a reply of its own starts: it quotes that reply.
pub const UNDO: &str = "Please undo the last step you took on my behalf";
/// How the note before a move starts.
const MOVE: &str = "This session is about to move to another machine.";

/// Whether a session's user message is one pooltime wrote, whoever pressed the key: none of it
/// is what the owner said.
pub fn is_pooltimes(text: &str) -> bool {
    let text = text.trim_start();
    [POOLTIME, UNDO, MOVE].iter().any(|l| text.starts_with(l))
}

/// Whether it is the removed Assistant asking for something.
pub fn is_ask(text: &str) -> bool {
    text.trim_start().starts_with(LEAD)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let asks = format!("{LEAD} Your question has not been answered.");
        assert!(is_pooltimes(&asks) && is_ask(&asks));
        assert!(!is_pooltimes("Use pooltime for it"));
    }
}
