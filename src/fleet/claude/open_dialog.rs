//! Which question dialog a waiting session has open, by the id of its call. A hook that waits
//! beside the dialog says so too (`agent::dialogs`), but none does after the agent restarted.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::fleet::agent::files::{version, Version};
use crate::fleet::proto::{Asked, SessionInfo, ASKED_MAX};

/// What each waiting session's transcript showed when last read, so it is read again only when it
/// changed.
#[derive(Debug, Default)]
pub struct OpenDialogs {
    read: Mutex<HashMap<PathBuf, (Version, Open)>>,
}

/// The dialog that is open and what it asks, where it is one, and whether several are.
type Open = (Option<String>, bool, Option<Asked>);

/// What a dialog called with `questions` asks.
fn asked(questions: &serde_json::Value) -> Option<Asked> {
    let all = questions.as_array()?;
    let text = all.first()?.get("question")?.as_str()?;
    Some(Asked {
        text: text.chars().take(ASKED_MAX).collect(),
        more: u32::try_from(all.len() - 1).unwrap_or(u32::MAX),
    })
}

impl OpenDialogs {
    /// Set the open dialog of each of `rows` (a session and its transcript), all those of a
    /// profile, that waits at one by Claude Code's word.
    pub fn apply(&self, rows: &mut [(SessionInfo, Option<PathBuf>)]) {
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        let mut there = HashSet::new();
        for (s, transcript) in rows {
            let at_one = s
                .needs
                .as_deref()
                .is_some_and(crate::fleet::dialog::is_line);
            let Some(path) = transcript.as_ref().filter(|_| at_one) else {
                continue;
            };
            let Ok(now) = std::fs::metadata(path).map(|m| version(&m)) else {
                continue;
            };
            (s.dialog, s.dialogs, s.asked) = match read.get(path) {
                Some((then, open)) if *then == now => open.clone(),
                _ => {
                    let open = super::peek::dialogs(path).map_or_else(Vec::new, |d| d.open);
                    let id = match open.as_slice() {
                        [(id, _)] if !id.is_empty() => Some(id.clone()),
                        _ => None,
                    };
                    let asks = match open.as_slice() {
                        [(_, questions)] => asked(questions),
                        _ => None,
                    };
                    let open = (id, open.len() > 1, asks);
                    read.insert(path.clone(), (now, open.clone()));
                    open
                }
            };
            there.insert(path.clone());
        }
        read.retain(|path, _| there.contains(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ask(id: &str) -> String {
        json!({"type": "assistant", "uuid": id, "message": {"content": [
            {"type": "tool_use", "id": id, "name": "AskUserQuestion",
             "input": {"questions": [{"question": "Which one?"}]}}]}})
        .to_string()
    }

    fn answer(id: &str) -> String {
        json!({"type": "user", "uuid": format!("a-{id}"), "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": "A"}]}})
        .to_string()
    }

    #[test]
    fn the_one_dialog_that_is_open_is_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let dialogs = OpenDialogs::default();
        let look = |needs: Option<&str>, lines: &[String]| {
            std::fs::write(&path, lines.join("\n") + "\n").unwrap();
            let s = SessionInfo {
                needs: needs.map(str::to_owned),
                ..Default::default()
            };
            let mut rows = [(s, Some(path.clone()))];
            dialogs.apply(&mut rows);
            let s = &rows[0].0;
            // Said where the one that is open is known.
            let said = s.asked.as_ref().map(|a| (a.text.as_str(), a.more));
            assert_eq!(said, s.dialog.is_some().then_some(("Which one?", 0)));
            (s.dialog.clone(), s.dialogs)
        };
        let needs = Some("answer: Which one? (A / B)");
        let two = json!([{"question": "Which one?"}, {"question": "When?"}]);
        let said = asked(&two).map(|a| (a.text, a.more));
        assert_eq!(said, Some(("Which one?".into(), 1)));
        assert_eq!(asked(&json!([])), None);
        let one = |id: &str| (Some(id.to_owned()), false);
        assert_eq!(look(needs, &[ask("d1")]), one("d1"));
        assert_eq!(look(needs, &[ask("d1"), answer("d1")]), (None, false));
        let next = [ask("d1"), answer("d1"), ask("d2")];
        assert_eq!(look(needs, &next), one("d2"));
        let two = [ask("d1"), ask("d2")];
        assert_eq!(look(needs, &two), (None, true), "which one?");
        // Only for a session that is at a dialog.
        for other in [None, Some("approve Bash"), Some("Which one?")] {
            assert_eq!(look(other, &[ask("d1")]), (None, false));
        }
        assert!(dialogs.read.lock().unwrap().is_empty());
    }
}
