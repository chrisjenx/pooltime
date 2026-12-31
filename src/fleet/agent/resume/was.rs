//! What each session is at, written down as it goes, and read back when their processes are gone.
//!
//! Claude Code's own file of a job says it too, but only until its service starts again for any
//! session: then every job whose process is gone is `failed`, and the rest of it is cleared. A
//! planned shutdown clears an open question before that (`docs/spikes.md`).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fleet::claude::activity::is_wake_kind;
use crate::fleet::claude::state::JobState;
use crate::fleet::proto::{SessionInfo, SessionState, SessionStatus};

/// What a session was at. The order is the order they are resumed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Turn,
    /// Its turn was over, and something it had started still ran.
    Work,
    /// At a question dialog.
    Question,
    /// At a plan it wants approved.
    Plan,
    /// At a permission prompt.
    Prompt,
    /// It had asked its user something in its text.
    Asked,
    /// Nothing but a schedule or a wake-up to come.
    Schedule,
    Idle,
    Finished,
}

impl What {
    /// Nothing that it would go on with.
    pub fn rests(self) -> bool {
        matches!(self, What::Idle | What::Finished)
    }

    /// It waits for its user.
    pub fn asks(self) -> bool {
        matches!(
            self,
            What::Question | What::Plan | What::Prompt | What::Asked
        )
    }

    pub fn words(self) -> &'static str {
        match self {
            What::Turn => "in a turn",
            What::Work => "at work in the background",
            What::Question => "at a question",
            What::Plan => "at a plan",
            What::Prompt => "at a permission prompt",
            What::Asked => "waiting for an answer",
            What::Schedule => "on a schedule",
            What::Idle => "idle",
            What::Finished => "finished",
        }
    }
}

/// A session with a process, as last seen.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Was {
    pub profile: String,
    pub job: String,
    pub name: String,
    pub cwd: String,
    pub pid: u32,
    pub what: What,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
    /// Since when its process is gone (Unix ms), if not for long: in a shutdown the sessions may end
    /// before the agent does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gone: Option<u64>,
    /// Since when it sleeps while a command of its own runs on ([`super::ended`], Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asleep: Option<u64>,
}

/// `running.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Running {
    /// The boot of the machine it was written in.
    pub boot: String,
    /// When (Unix ms): about when the machine went down, once it did.
    pub at: u64,
    pub sessions: BTreeMap<String, Was>,
}

/// Whether Claude Code's file still says what the session was at.
fn intact(job: &JobState) -> bool {
    job.state.as_deref().is_some_and(|s| s != "failed")
}

/// What a job's file says its session is at. `busy`: by the listing, for a file without a `tempo`.
fn of_job(job: &JobState, busy: bool) -> What {
    let kinds = job.in_flight.as_ref().map_or(&[][..], |f| &f.kinds);
    let count =
        |n: fn(&crate::fleet::claude::state::InFlight) -> u32| job.in_flight.as_ref().map_or(0, n);
    let works = kinds.iter().any(|k| !is_wake_kind(k))
        || (kinds.is_empty() && count(|f| f.tasks) > 0)
        || count(|f| f.monitors) > 0
        || !job.shells.is_empty()
        || job.others_run;
    match job.tempo.as_deref() {
        Some("active") => What::Turn,
        None if busy => What::Turn,
        Some("blocked") => match job.needs.as_deref() {
            Some(n) if crate::fleet::dialog::is_line(n) => What::Question,
            _ => What::Prompt,
        },
        _ if count(|f| f.queued) > 0 => What::Turn,
        _ if works => What::Work,
        _ if !kinds.is_empty() => What::Schedule,
        _ if job.state.as_deref() == Some("blocked") => What::Asked,
        _ if matches!(job.state.as_deref(), Some("done" | "stopped")) => What::Finished,
        _ => What::Idle,
    }
}

/// What the listed session `s`, which has a process, is at.
pub fn now(s: &SessionInfo, job: Option<&JobState>) -> What {
    if s.dialog.is_some() || s.dialogs || s.question.is_some() {
        return What::Question;
    }
    let what = job.map_or(What::Idle, |j| {
        of_job(j, s.status == Some(SessionStatus::Busy))
    });
    match s.status {
        // It stands at something, whatever its file says yet. One that asked in its text is idle.
        Some(SessionStatus::Waiting) => match (what, s.needs.as_deref()) {
            (What::Question, _) => What::Question,
            (_, Some(n)) if crate::fleet::dialog::is_line(n) => What::Question,
            _ => What::Prompt,
        },
        // `blocked` is also said of a session whose turn is over.
        Some(SessionStatus::Idle) if what == What::Prompt => What::Asked,
        Some(SessionStatus::Idle) if what == What::Turn => What::Turn,
        _ if job.is_none() && s.status == Some(SessionStatus::Busy) => What::Turn,
        _ if what == What::Idle && s.state == SessionState::Blocked => What::Asked,
        _ => what,
    }
}

/// How a conversation ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// The turn is over, or that can't be told.
    Over,
    /// The model was to say something.
    Model,
    /// A call of this tool has no result.
    Call(String),
}

/// The most of a transcript's end that is read.
const TAIL: u64 = 8 << 20;

/// How the conversation in `transcript` ends, and when it was last written.
pub fn end_of(transcript: &Path) -> (End, Option<SystemTime>) {
    use std::io::{Read, Seek, SeekFrom};
    let read = || -> std::io::Result<(String, SystemTime)> {
        let mut f = std::fs::File::open(transcript)?;
        let meta = f.metadata()?;
        f.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL)))?;
        let mut bytes = Vec::new();
        f.take(TAIL).read_to_end(&mut bytes)?;
        Ok((
            String::from_utf8_lossy(&bytes).into_owned(),
            meta.modified()?,
        ))
    };
    let Ok((text, written)) = read() else {
        return (End::Over, None);
    };
    let mut end = End::Over;
    let mut open: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        // A line that was being written when the power went is no row.
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let flag = |k: &str| row.get(k).and_then(Value::as_bool) == Some(true);
        let kind = row.get("type").and_then(Value::as_str).unwrap_or_default();
        if flag("isSidechain") || flag("isMeta") || !matches!(kind, "user" | "assistant") {
            continue;
        }
        let content = row.pointer("/message/content");
        let blocks: Vec<&Value> = match content {
            Some(Value::Array(all)) => all.iter().collect(),
            _ => Vec::new(),
        };
        let of = |b: &Value, k: &str| {
            b.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        if kind == "assistant" {
            for b in blocks {
                match of(b, "type").as_str() {
                    "tool_use" => open.push((of(b, "id"), of(b, "name"))),
                    "text" => end = End::Over,
                    // It was still thinking.
                    _ => end = End::Model,
                }
            }
            continue;
        }
        let mut said = content
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut results = false;
        for b in blocks {
            match of(b, "type").as_str() {
                "tool_result" => {
                    results = true;
                    let id = of(b, "tool_use_id");
                    open.retain(|(o, _)| *o != id);
                }
                "text" => said.push_str(&of(b, "text")),
                _ => {}
            }
        }
        let said = said.trim_start();
        if said.starts_with("[Request interrupted by user") {
            // Its user stopped it.
            open.clear();
            end = End::Over;
        } else if results || !(said.starts_with("<command-") || said.starts_with("<local-command"))
        {
            end = End::Model;
        }
        if !results && !said.is_empty() {
            // Said after a call that never got its result: the session went on without it.
            open.clear();
        }
    }
    match open.pop() {
        Some((_, tool)) => (End::Call(tool), Some(written)),
        None => (end, Some(written)),
    }
}

/// What a session whose process is gone was at: what was written down (`was`, at `at`), with what
/// its file (`job`) and its conversation say since. The conversation is the surest and the newest.
pub fn settle(
    was: What,
    at: u64,
    job: Option<&JobState>,
    end: &End,
    written: Option<SystemTime>,
) -> What {
    let by_file = job
        .filter(|j| intact(j))
        .map(|j| of_job(j, was == What::Turn));
    let written = written.map_or(0, crate::util::unix_ms);
    // It went on for long after the last look, with no agent there, and came to an end.
    let ended = *end == End::Over && written > at.saturating_add(60_000);
    if by_file.is_none() && ended && !matches!(was, What::Work | What::Schedule) {
        return What::Finished;
    }
    let mut what = by_file.unwrap_or(was);
    let asked = was.asks();
    // `tempo` is `blocked` while it stands at something, also where that was only its text.
    if asked && (what.rests() || what == What::Prompt) {
        let still = match was {
            What::Asked => written <= at.saturating_add(2_000),
            _ => *end != End::Over,
        };
        if still {
            what = was;
        }
    }
    // Written lately: a turn that began, or was cut off, after the last look.
    let fresh = written.saturating_add(60_000) >= at;
    match end {
        End::Over => what,
        End::Call(tool) if tool == crate::fleet::dialog::TOOL => match what {
            _ if !fresh && what.rests() => what,
            _ => What::Question,
        },
        End::Call(tool) if tool == "ExitPlanMode" && (fresh || !what.rests()) => What::Plan,
        End::Call(_) | End::Model => match what {
            What::Idle | What::Finished | What::Schedule | What::Work | What::Asked if fresh => {
                What::Turn
            }
            _ => what,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::state;
    use serde_json::json;

    fn job(v: Value) -> JobState {
        state::parse(&v.to_string()).unwrap()
    }

    /// As Claude Code writes it for a session with a process.
    fn at(state: &str, tempo: &str, kinds: &[&str], needs: Option<&str>) -> JobState {
        job(json!({"state": state, "tempo": tempo, "needs": needs,
            "inFlight": {"tasks": kinds.len(), "queued": 0, "kinds": kinds, "drainableMonitors": 0}}))
    }

    #[test]
    fn what_a_listed_session_is_at() {
        use SessionStatus::{Busy, Idle, Waiting};
        let line = Some("answer: Which color? (Red · Blue)");
        for (j, status, want) in [
            (at("working", "active", &[], None), Busy, What::Turn),
            (
                at("working", "idle", &["local_bash"], None),
                Busy,
                What::Work,
            ),
            (
                at("working", "idle", &["local_bash", "session_cron"], None),
                Idle,
                What::Work,
            ),
            (
                at("working", "idle", &["session_cron"], None),
                Idle,
                What::Schedule,
            ),
            (at("working", "blocked", &[], line), Waiting, What::Question),
            (
                at("working", "blocked", &[], Some("approve Bash: rm x")),
                Waiting,
                What::Prompt,
            ),
            (
                at("blocked", "blocked", &[], Some("Which one?")),
                Idle,
                What::Asked,
            ),
            (
                at("blocked", "idle", &[], Some("Which one?")),
                Idle,
                What::Asked,
            ),
            (at("done", "idle", &[], None), Idle, What::Finished),
            (at("working", "idle", &[], None), Idle, What::Idle),
            // Failed (no model answered, say) and left there.
            (at("failed", "idle", &[], None), Idle, What::Idle),
        ] {
            let s = SessionInfo {
                status: Some(status),
                ..Default::default()
            };
            assert_eq!(now(&s, Some(&j)), want, "{j:?}");
        }
        let s = SessionInfo {
            status: Some(Busy),
            ..Default::default()
        };
        assert_eq!(now(&s, None), What::Turn);
    }

    const T: u64 = 1_800_000_000_000;

    fn settled(was: What, job: Option<&JobState>, end: End) -> What {
        let written = std::time::UNIX_EPOCH + std::time::Duration::from_millis(T);
        settle(was, T, job, &end, Some(written))
    }

    #[test]
    fn what_a_dead_session_was_at() {
        let call = |t: &str| End::Call(t.into());
        // Cleared, as Claude Code's service leaves it: what was written down counts.
        let cleared = job(json!({"state": "failed", "tempo": "idle"}));
        for file in [None, Some(&cleared)] {
            for (was, end, want) in [
                (What::Turn, call("Bash"), What::Turn),
                (What::Turn, End::Model, What::Turn),
                (What::Turn, End::Over, What::Turn),
                (What::Work, End::Over, What::Work),
                (What::Schedule, End::Over, What::Schedule),
                (What::Question, call("AskUserQuestion"), What::Question),
                (What::Prompt, call("Bash"), What::Prompt),
                (What::Prompt, call("ExitPlanMode"), What::Plan),
                (What::Asked, End::Over, What::Asked),
                (What::Finished, End::Over, What::Finished),
                (What::Idle, End::Over, What::Idle),
                // A turn that began after the last look.
                (What::Idle, End::Model, What::Turn),
                (What::Finished, call("Bash"), What::Turn),
                (What::Idle, call("AskUserQuestion"), What::Question),
            ] {
                assert_eq!(settled(was, file, end.clone()), want, "{was:?} {end:?}");
            }
        }
        // A planned shutdown cleared the question, and left the rest.
        let idle = at("working", "idle", &[], None);
        assert_eq!(
            settled(What::Question, Some(&idle), call("AskUserQuestion")),
            What::Question
        );
        assert_eq!(
            settled(What::Prompt, Some(&idle), call("Bash")),
            What::Prompt
        );
        assert_eq!(settled(What::Asked, Some(&idle), End::Over), What::Asked);
        // Its turn ended after the last look.
        assert_eq!(settled(What::Turn, Some(&idle), End::Over), What::Idle);
        let bg = at("working", "idle", &["local_bash"], None);
        assert_eq!(settled(What::Turn, Some(&bg), End::Over), What::Work);
        let done = at("done", "idle", &[], None);
        assert_eq!(settled(What::Turn, Some(&done), End::Over), What::Finished);
        // Went on for an hour without an agent, and ended.
        let later = std::time::UNIX_EPOCH + std::time::Duration::from_millis(T + 3_600_000);
        assert_eq!(
            settle(What::Turn, T, None, &End::Over, Some(later)),
            What::Finished
        );
        // An old call that was never answered is no turn.
        assert_eq!(settle(What::Idle, T, None, &End::Model, None), What::Idle);
    }

    #[test]
    fn how_a_conversation_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let user = |c: Value| json!({"type": "user", "message": {"content": c}});
        let model = |c: Value| json!({"type": "assistant", "message": {"content": [c]}});
        let call = |id: &str, name: &str| {
            model(json!({"type": "tool_use", "id": id, "name": name, "input": {}}))
        };
        let result =
            |id: &str| user(json!([{"type": "tool_result", "tool_use_id": id, "content": "x"}]));
        let text = || model(json!({"type": "text", "text": "ok"}));
        let end = |rows: &[Value]| {
            let all: Vec<String> = rows.iter().map(Value::to_string).collect();
            // The last line was cut off.
            std::fs::write(&path, all.join("\n") + "\n{\"type\":\"assis").unwrap();
            end_of(&path).0
        };
        let go = || user(json!("go"));
        assert_eq!(end(&[go()]), End::Model);
        assert_eq!(end(&[go(), text()]), End::Over);
        assert_eq!(
            end(&[go(), text(), call("a", "Bash")]),
            End::Call("Bash".into())
        );
        assert_eq!(end(&[go(), call("a", "Bash"), result("a")]), End::Model);
        assert_eq!(
            end(&[go(), call("a", "Bash"), result("a"), text()]),
            End::Over
        );
        assert_eq!(
            end(&[go(), call("a", "A"), call("b", "B"), result("b")]),
            End::Call("A".into())
        );
        assert_eq!(
            end(&[
                go(),
                call("a", "Bash"),
                user(json!([{"type": "text", "text": "[Request interrupted by user]"}]))
            ]),
            End::Over
        );
        assert_eq!(
            end(&[
                go(),
                text(),
                user(json!("<local-command-stdout>x</local-command-stdout>"))
            ]),
            End::Over
        );
        let mut side = call("s", "Bash");
        side["isSidechain"] = json!(true);
        assert_eq!(end(&[go(), text(), side]), End::Over);
        assert_eq!(end_of(&dir.path().join("none")), (End::Over, None));
    }
}
