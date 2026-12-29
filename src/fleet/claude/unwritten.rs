//! A question dialog that is open but not in its session's transcript. Claude Code (2.1.358) mostly
//! writes the call when the dialog opens, but not always, and then only once it is answered (#560;
//! when is not known: not for a call alone, after or beside others, two dialogs at once, or a
//! response that stalls or is cut off after it). Until then only the job's `state.json` has it, with the questions and their options under
//! `block.questions` (no headers, and not whether a question takes several).
//!
//! It has no id there, so it gets one of pooltime's own ([`stand_in`]). That is made of what stays
//! the same while the dialog is open, so everything that looks finds the same one, and the call still
//! goes by it once it is written ([`DialogRows::real`]).

use std::path::{Path, PathBuf};
use std::time::Duration;

use pooltime_plugin::OpenQuestion;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::peek::{self, DialogRows};
use crate::fleet::agent::dialogs::{names, same};

/// How a [`stand_in`] starts. No id of Claude Code's does.
const PREFIX: &str = "unwritten:";

/// How long a dialog is open before it counts as not written: the call may come a few seconds after
/// it (over 6 were seen), and the dialog would be another one by its id then.
pub const AFTER: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(20)
};

/// A dialog that only `state.json` has.
#[derive(Debug)]
pub struct Unwritten {
    pub id: String,
    /// Its questions, as far as they are there.
    pub raw: Value,
    /// When it opened (Unix ms), or the file was last written since.
    pub at: u64,
}

impl Unwritten {
    /// Whether it has been open for [`AFTER`].
    pub fn stays(&self) -> bool {
        crate::util::now_ms() >= self.at.saturating_add(AFTER.as_millis() as u64)
    }

    /// As views are shown it.
    pub fn question(&self) -> OpenQuestion {
        OpenQuestion {
            tool_use_id: self.id.clone(),
            questions: peek::questions(&json!({"questions": self.raw})),
            at: Some(self.at),
        }
    }
}

/// The id of the dialog that asks `questions` in the transcript `of` (its file's name), after `before`:
/// the last one there with the same questions that is over, as the same may be asked again.
pub(super) fn stand_in(of: &str, questions: &Value, before: Option<&str>) -> String {
    let parts = json!([of, names(questions), before]).to_string();
    let hash = hex::encode(Sha256::digest(parts.as_bytes()));
    format!("{PREFIX}{}", &hash[..24])
}

pub fn is_stand_in(id: &str) -> bool {
    id.starts_with(PREFIX)
}

/// The `state.json` of the job whose session has its transcript at `transcript`.
pub fn state_file(transcript: &Path) -> Option<PathBuf> {
    // <profile>/projects/<folder>/<session>.jsonl
    let config_dir = transcript.ancestors().nth(3)?;
    let session = transcript.file_stem()?.to_str()?;
    let job = peek::job_for_session(config_dir, session)?;
    Some(super::jobfiles::job_path(config_dir, &job)?.join("state.json"))
}

/// What the file at `state` says, `None` while it can't be read (Claude Code may be writing it).
pub fn read(state: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(state).ok()?).ok()
}

/// The dialog that the session waits at by its `state`, where its transcript, with these `rows`,
/// doesn't have it.
pub fn open(state: &Value, rows: &DialogRows) -> Option<Unwritten> {
    if !at_dialog(state) {
        return None;
    }
    let raw = state.pointer("/block/questions")?;
    if names(raw)?.is_empty() || rows.open.iter().any(|(_, q)| same(q, raw)) {
        return None;
    }
    let at = super::state::parse_iso_ms(state.get("updatedAt")?.as_str()?)?;
    let last = rows.done.iter().rfind(|d| same(&d.raw, raw));
    // Just answered, and the file doesn't say so yet.
    if last.is_some_and(|d| d.at.is_none_or(|over| over >= at)) {
        return None;
    }
    Some(Unwritten {
        id: stand_in(&rows.of, raw, last.map(|d| d.id.as_str())),
        raw: raw.clone(),
        at,
    })
}

/// [`open`], by the session's transcript, which is read only while it waits at a dialog.
pub fn of_session(state: &Value, transcript: &Path) -> Option<Unwritten> {
    let rows = at_dialog(state).then(|| peek::dialogs(transcript))??;
    open(state, &rows)
}

fn at_dialog(state: &Value) -> bool {
    let needs = state.get("needs").and_then(Value::as_str);
    needs.is_some_and(crate::fleet::dialog::is_line)
}

/// Whether the dialog with the stand-in `id` is open by the file at `state`. `None` where that can't be
/// told: the file can't be read, or the session waits for something else, which may be in front of the
/// dialog (a subagent's permission prompt, say, or another dialog).
pub fn is_open(state: &Path, rows: &DialogRows, id: &str) -> Option<bool> {
    let state = read(state)?;
    let blocked = state.get("tempo").and_then(Value::as_str) == Some("blocked");
    if !at_dialog(&state) {
        return (!blocked).then_some(false);
    }
    let u = open(&state, rows)?;
    // The same asked again: that one is over.
    let before = rows.done.iter().map(|d| Some(d.id.as_str()));
    let mut asked = before.chain([None]);
    let again = asked.any(|before| stand_in(&rows.of, &u.raw, before) == id);
    match u.id == id {
        true => Some(true),
        false => again.then_some(false),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A job's `state.json` at a dialog with `questions`, since `at` (as in the file).
    pub fn state_at(session: &str, questions: &Value, at: &str) -> Value {
        let kept = |q: &Value| json!({"question": q["question"], "options": q["options"]});
        let kept: Vec<Value> = questions.as_array().unwrap().iter().map(kept).collect();
        json!({"sessionId": session, "state": "working", "tempo": "blocked", "updatedAt": at,
               "needs": format!("answer: {}", kept[0]["question"].as_str().unwrap()),
               "block": {"questions": kept}})
    }

    fn ask(id: &str, questions: &Value) -> Value {
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": id,
            "name": "AskUserQuestion", "input": {"questions": questions}}]}})
    }

    fn answer(id: &str, at: &str) -> Value {
        json!({"type": "user", "timestamp": at, "message": {"content": [
            {"type": "tool_result", "tool_use_id": id, "content": "A"}]}})
    }

    #[test]
    fn a_dialog_that_only_the_state_has_keeps_its_id_once_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.jsonl");
        let rows = |all: &[Value]| {
            let text: String = all.iter().map(|r| format!("{r}\n")).collect();
            std::fs::write(&path, text).unwrap();
            peek::dialogs(&path).unwrap()
        };
        let merge = json!([{"question": "Merge it?", "header": "Merge", "multiSelect": false,
                            "options": [{"label": "Yes"}, {"label": "No"}]}]);
        let state = state_at("s1", &merge, "2026-12-28T10:00:00Z");
        let id = |state: &Value, all: &[Value]| open(state, &rows(all)).map(|u| u.id);

        let first = id(&state, &[]).unwrap();
        assert!(is_stand_in(&first));
        let other = json!([{"question": "Which one?"}]);
        let beside = [ask("t0", &other)];
        assert_eq!(id(&state, &beside), Some(first.clone()), "another is open");
        // Written meanwhile: it goes by the call's id, and by this one still.
        let mut all = vec![ask("t1", &merge)];
        assert_eq!(id(&state, &all), None);
        assert_eq!(rows(&all).real(&first), "t1");
        // Answered, and the file still says what it did.
        all.push(answer("t1", "2026-12-28T10:05:00Z"));
        assert_eq!(id(&state, &all), None);
        assert_eq!(rows(&all).real(&first), "t1");
        // The same asked again is another one.
        let again = state_at("s1", &merge, "2026-12-28T10:06:00Z");
        let second = id(&again, &all).unwrap();
        assert_ne!(second, first);
        all.push(ask("t2", &merge));
        let both = rows(&all);
        assert_eq!((both.real(&first), both.real(&second)), ("t1", "t2"));
        assert_eq!(both.real("t9"), "t9");
    }

    #[test]
    fn a_state_that_is_at_no_dialog_has_none() {
        let asks = json!([{"question": "Merge it?"}]);
        let at = state_at("s1", &asks, "2026-12-28T10:00:00Z");
        let rows = DialogRows::default();
        assert!(open(&at, &rows).is_some_and(|u| u.stays()));
        for (k, v) in [
            ("needs", json!("approve Bash: ls")),
            ("needs", json!(null)),
            ("block", json!(null)),
            ("block", json!({"questions": []})),
            ("block", json!({"questions": [{"text": "?"}]})),
            ("updatedAt", json!("lately")),
        ] {
            let mut state = at.clone();
            state[k] = v;
            assert!(open(&state, &rows).is_none(), "{state}");
        }
        let now = time::OffsetDateTime::now_utc() + time::Duration::seconds(5);
        let now = now.format(&time::format_description::well_known::Rfc3339);
        let new = state_at("s1", &asks, &now.unwrap());
        assert!(
            open(&new, &rows).is_some_and(|u| !u.stays()),
            "it may be written yet"
        );
    }
}
