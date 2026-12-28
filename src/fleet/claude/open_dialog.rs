//! Which question dialog a waiting session has open, by the id of its call. A hook that waits
//! beside the dialog says so too (`agent::dialogs`), but none does after the agent restarted.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::fleet::agent::files::{version, Version};
use crate::fleet::proto::SessionInfo;

/// What each waiting session's transcript showed when last read, so it is read again only when it
/// changed.
#[derive(Debug, Default)]
pub struct OpenDialogs {
    read: Mutex<HashMap<PathBuf, (Version, Open)>>,
}

/// The dialog that is open, where it is one, and whether several are.
type Open = (Option<String>, bool);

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
            (s.dialog, s.dialogs) = match read.get(path) {
                Some((then, open)) if *then == now => open.clone(),
                _ => {
                    let open = super::peek::dialogs(path).map_or_else(Vec::new, |d| d.open);
                    let id = match open.as_slice() {
                        [(id, _)] if !id.is_empty() => Some(id.clone()),
                        _ => None,
                    };
                    let open = (id, open.len() > 1);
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
            (s.dialog.clone(), s.dialogs)
        };
        let needs = Some("answer: Which one? (A / B)");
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
