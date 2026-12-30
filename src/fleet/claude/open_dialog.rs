//! Which question dialog a waiting session has open, by the id of its call. A hook that waits
//! beside the dialog says so too (`agent::dialogs`), but there may be none. One that the transcript
//! doesn't have goes by an id of pooltime's own ([`unwritten`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::peek::{self, DialogRows};
use super::unwritten::{self, Unwritten};
use crate::fleet::agent::files::{version, Version};
use crate::fleet::proto::{Asked, SessionInfo, SessionStatus, ASKED_MAX};

/// What each waiting session's transcript showed when last read, so it is read again only when it
/// changed.
#[derive(Debug, Default)]
pub struct OpenDialogs {
    read: Mutex<HashMap<PathBuf, (Version, DialogRows)>>,
    /// The dialogs that are not written, by their ids: when each was first and last seen. Its file says
    /// only when it was last written itself, which may be again while the dialog is open.
    seen: Mutex<HashMap<String, (Instant, Instant)>>,
}

/// How long a dialog that is not looked at any more is remembered.
const FORGET: Duration = Duration::from_secs(60 * 60);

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
    /// Whether `u` has been open for so long that its call won't come any more ([`unwritten::AFTER`]).
    pub fn stays(&self, u: &Unwritten) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        seen.retain(|_, (_, last)| now.duration_since(*last) < FORGET);
        let its = seen.entry(u.id.clone()).or_insert((now, now));
        its.1 = now;
        // It may have been open before this agent was there.
        if let Some(before) = now.checked_sub(unwritten::AFTER).filter(|_| u.stays()) {
            its.0 = its.0.min(before);
        }
        now.duration_since(its.0) >= unwritten::AFTER
    }

    /// Set the open dialog of each of `rows` (a session and its transcript), all those of the
    /// profile in `config_dir`, that waits at one by Claude Code's word.
    pub fn apply(&self, config_dir: &Path, rows: &mut [(SessionInfo, Option<PathBuf>)]) {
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
            if read.get(path).is_none_or(|(then, _)| *then != now) {
                let rows = peek::dialogs(path).unwrap_or_default();
                read.insert(path.clone(), (now, rows));
            }
            there.insert(path.clone());
            let Some((_, dialogs)) = read.get(path) else {
                continue;
            };
            // Only a process that waits is at one: the file of one that ended may still say so.
            let waits = s.status == Some(SessionStatus::Waiting);
            let state = waits.then(|| peek::read_state(config_dir, &s.job_id));
            if let Some(u) = state.flatten().and_then(|s| unwritten::open(&s, dialogs)) {
                s.asked = asked(&u.raw);
                if self.stays(&u) {
                    s.dialog = Some(u.id.clone());
                    s.question = Some(u.question());
                }
                continue;
            }
            (s.dialog, s.asked) = match dialogs.open.as_slice() {
                [(id, questions)] => (Some(id.clone()), asked(questions)),
                _ => (None, None),
            };
            s.dialog.take_if(|id| id.is_empty());
            s.dialogs = dialogs.open.len() > 1;
            s.dialog_ended = s.dialog.is_some() && s.status.is_none() && s.pid.is_none();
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
            dialogs.apply(dir.path(), &mut rows);
            let s = &rows[0].0;
            assert_eq!(s.dialog_ended, s.dialog.is_some(), "no process");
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

    #[test]
    fn a_dialog_whose_process_runs_has_not_ended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, ask("d1") + "\n").unwrap();
        for (status, pid, ended) in [
            (None, None, true),
            (Some(SessionStatus::Waiting), Some(7), false),
            (Some(SessionStatus::Unknown), None, false),
            (None, Some(7), false),
        ] {
            let s = SessionInfo {
                needs: Some("answer: Which one? (A / B)".into()),
                status,
                pid,
                ..Default::default()
            };
            let mut rows = [(s, Some(path.clone()))];
            OpenDialogs::default().apply(dir.path(), &mut rows);
            let s = &rows[0].0;
            assert_eq!(s.dialog.as_deref(), Some("d1"));
            assert_eq!(s.dialog_ended, ended, "{status:?} {pid:?}");
        }
    }

    #[test]
    fn a_dialog_that_is_not_written_is_told_from_the_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        std::fs::write(&path, ask("d1") + "\n" + &answer("d1") + "\n").unwrap();
        let asks = json!([
            {"question": "Merge it?", "options": [{"label": "Yes", "description": "now"}, {"label": "No"}]},
            {"question": "When?", "options": [{"label": "Today"}, {"label": "Later"}]}]);
        let job = dir.path().join("jobs/job1");
        std::fs::create_dir_all(&job).unwrap();
        let state = unwritten::tests::state_at("s1", &asks, "2026-12-28T10:00:00Z");
        std::fs::write(job.join("state.json"), state.to_string()).unwrap();
        let dialogs = OpenDialogs::default();
        let look = |status| {
            let s = SessionInfo {
                job_id: "job1".into(),
                needs: Some("answer: Merge it? (Yes · No)".into()),
                status: Some(status),
                ..Default::default()
            };
            let mut rows = [(s, Some(path.clone()))];
            dialogs.apply(dir.path(), &mut rows);
            let [(s, _)] = rows;
            s
        };
        let s = look(SessionStatus::Waiting);
        let said = s.asked.map(|a| (a.text, a.more));
        assert_eq!(said, Some(("Merge it?".into(), 1)));
        let q = s.question.unwrap();
        assert_eq!(s.dialog.as_ref(), Some(&q.tool_use_id));
        let labels = q.questions[0].options.iter().map(|o| o.label.as_str());
        assert_eq!(labels.collect::<Vec<_>>(), ["Yes", "No"]);
        assert_eq!(q.questions[1].question, "When?");
        // The file is written again meanwhile.
        let now = time::OffsetDateTime::now_utc();
        let now = now.format(&time::format_description::well_known::Rfc3339);
        let again = unwritten::tests::state_at("s1", &asks, &now.unwrap());
        std::fs::write(job.join("state.json"), again.to_string()).unwrap();
        assert!(look(SessionStatus::Waiting).question.is_some());
        // Its process is gone.
        let s = look(SessionStatus::Idle);
        assert_eq!((s.dialog, s.question, s.asked), (None, None, None));
    }
}
