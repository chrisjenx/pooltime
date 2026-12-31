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

/// `text` without the messages of pooltime's in it: all that waited for a session to start is one
/// message, each from a new line on. A note of pooltime's can quote others over several lines, and one
/// whose end can't be told goes to the end of `text`: better a word of the owner's too few than
/// somebody else's as theirs.
pub fn without_pooltimes(text: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        rest = match is_pooltimes(line) {
            true => after_its_own(line, after).trim_start_matches(['\n', '\r']),
            false => {
                kept.push(line);
                after
            }
        };
    }
    kept.join("\n").trim().to_owned()
}

/// What follows the message of pooltime's that starts with `line` in `after`.
fn after_its_own<'a>(line: &str, after: &'a str) -> &'a str {
    use crate::fleet::agent::{moves::target::NOTE_ENDS, resume};
    let line = line.trim_start();
    // These quote others, or have more lines with no end of their own.
    let open = [
        LEAD,
        UNDO,
        "[pooltime] Your schedules did not come back",
        "[pooltime] The move to ",
        "[pooltime] This automatic notice ",
    ];
    if open.iter().any(|o| line.starts_with(o)) {
        return "";
    }
    if line.starts_with("[pooltime] This session moved from ") && !line.contains(NOTE_ENDS) {
        // It has the session's own handover in it, before this.
        let Some(at) = after.rfind(NOTE_ENDS) else {
            let quotes = line.contains("Your handover was: ");
            return if quotes { "" } else { after };
        };
        return after[at..].split_once('\n').map_or("", |(_, rest)| rest);
    }
    if !resume::note::starts(line) {
        return after;
    }
    let mut rest = after;
    while !rest.is_empty() {
        let (line, next) = rest.split_once('\n').unwrap_or((rest, ""));
        if !line.trim().is_empty() && !resume::note::has(line) {
            break;
        }
        rest = next;
    }
    rest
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

    #[test]
    fn only_what_pooltime_wrote_is_taken_out() {
        use crate::fleet::agent::moves::target::NOTE_ENDS;
        let moved = format!(
            "[pooltime] This session moved from a to b. Your handover was: Running:\n- CI run 12\n\n\
             Merge it when green. {NOTE_ENDS}, secrets and links. Start again."
        );
        let down = "[pooltime] mini-1 went down at noon and was back at one. It is you again.\n\n\
                    You were in the middle of a turn.\n\nEvery process you had then is gone: all.";
        for (text, want) in [
            (moved.clone(), ""),
            (
                format!("{moved}\npaint it\n\nand the roof"),
                "paint it\n\nand the roof",
            ),
            (
                format!("paint it\n{moved}\nand the roof"),
                "paint it\nand the roof",
            ),
            (down.to_owned(), ""),
            (format!("{down}\ngo on\n\nplease"), "go on\n\nplease"),
            (format!("{UNDO}:\n\nMerge it"), ""),
            (
                "[pooltime] Your schedules did not come back: a\nMerge it".into(),
                "",
            ),
            (
                "Is [pooltime] here?\n\nyes".into(),
                "Is [pooltime] here?\n\nyes",
            ),
        ] {
            assert_eq!(without_pooltimes(&text), want, "{text}");
        }
    }
}
