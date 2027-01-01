//! Claude Code's per-job `jobs/<id>/state.json`. Internal and unstable: read a few string fields
//! and ignore everything else.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::activity::is_wake_kind;
use crate::fleet::proto::SessionStatus;

#[derive(Debug, Default, PartialEq)]
pub struct JobState {
    pub detail: Option<String>,
    pub needs: Option<String>,
    /// `output.result`: what a finished turn came to, in a line.
    pub result: Option<String>,
    pub color: Option<String>,
    pub worktree_branch: Option<String>,
    pub cli_version: Option<String>,
    pub state: Option<String>,
    pub tempo: Option<String>,
    /// The session's current name (a rename lands here before `claude agents --json` sees it).
    pub name: Option<String>,
    /// Unix milliseconds, from the ISO 8601 `updatedAt`.
    pub updated_at: Option<u64>,
    /// Unix milliseconds, from the ISO 8601 `createdAt`.
    pub created_at: Option<u64>,
    /// The folder the session was started in (its worktree may be elsewhere).
    pub cwd: Option<String>,
    /// The session transcript (`linkScanPath`), when absolute.
    pub transcript: Option<PathBuf>,
    /// The session's id, written by `claude --bg` before it returns. It never changes: the
    /// fleet reports the session under it, whatever id `claude agents` shows.
    pub session_id: Option<String>,
    /// `resumeSessionId`: the transcript the job runs now, which a resume or compaction moves to
    /// a new id (and which `claude agents` reports while the job runs).
    pub resume_session_id: Option<String>,
    /// Ids the session's conversation had before a move brought it here under its first id
    /// ([`super::jobfiles::set_former_ids`]; pooltime's own file, not in `state.json`).
    pub former_ids: Vec<String>,
    /// `inFlight`: what the session started that is still pending.
    pub in_flight: Option<InFlight>,
    /// `inFlight` and `fan` say outright that nothing runs, is queued or is scheduled.
    pub nothing_pending: bool,
    /// The shells `fan` lists as running.
    pub shells: Vec<Shell>,
    /// `fan` lists something running that is no shell (a subagent, say).
    pub others_run: bool,
    /// `respawnFlags`: the flags a restart of the job runs with (`--model`, `--effort`, …;
    /// Claude Code keeps the session's own model and effort picks there).
    pub respawn_flags: Vec<String>,
    /// `providerEnv.CLAUDE_CODE_EFFORT_LEVEL`: an effort the environment fixes.
    pub effort_env: Option<String>,
    /// `queuedPrompt` is set: a message the session gets when it next starts.
    pub queued_prompt: bool,
}

/// `inFlight` of `state.json`: background work and wake-ups a session has pending.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct InFlight {
    /// Pending tasks of every kind (subagents, shells, MCP tasks, crons…).
    pub tasks: u32,
    /// Messages queued for the session's next turn.
    pub queued: u32,
    /// `drainableMonitors`: monitors still streaming events in.
    pub monitors: u32,
    /// Kinds of the pending tasks (`local_agent`, `local_bash`, `mcp_task`, `session_cron`…).
    pub kinds: Vec<String>,
}

impl InFlight {
    /// Whether any of it runs now: a subagent, a shell, an MCP task, a monitor or a kind this build
    /// does not know. Wake-ups alone only start the session again later.
    pub fn works(&self) -> bool {
        self.kinds.iter().any(|k| !is_wake_kind(k))
            || (self.kinds.is_empty() && self.tasks > 0)
            || self.monitors > 0
    }
}

/// A running shell of a session, from `fan` in `state.json`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shell {
    pub id: String,
    /// Its command on one line, cut with `…` when it is long.
    pub label: String,
    /// Unix milliseconds the command started.
    pub started_at: u64,
}

/// The shells of a session whose process runs, for the agent
/// ([`crate::fleet::agent::shell_waits`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Background {
    pub shells: Vec<Shell>,
    /// No turn runs, and nothing is pending but these shells (one at least) and wake-ups.
    pub only_shells: bool,
}

/// The running shells of `fan`, and whether anything else in it runs. Its to-dos are plans, not
/// work that runs.
fn fan(v: Option<&Value>) -> (Vec<Shell>, bool) {
    let (mut shells, mut others) = (Vec::new(), false);
    for e in v.and_then(Value::as_array).into_iter().flatten() {
        let text = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or_default();
        if !e.is_object() || e.get("doneAt").is_some_and(|d| !d.is_null()) {
            continue;
        }
        match text("kind") {
            "todo" => {}
            "shell" => {
                let started_at = e.get("startedAt").and_then(Value::as_u64);
                if let (false, Some(started_at)) = (text("id").is_empty(), started_at) {
                    shells.push(Shell {
                        id: text("id").to_owned(),
                        label: text("label").to_owned(),
                        started_at,
                    });
                }
            }
            _ => others = true,
        }
    }
    (shells, others)
}

/// Whether `inFlight` says of each thing it counts that there is none of it. Not where one is
/// missing or of another type: then this build doesn't know what runs.
fn nothing_in_flight(v: Option<&Value>) -> bool {
    v.is_some_and(|v| {
        let none = |k: &str| v.get(k).and_then(Value::as_u64) == Some(0);
        let kinds = v.get("kinds").and_then(Value::as_array);
        none("tasks")
            && none("queued")
            && none("drainableMonitors")
            && kinds.is_some_and(Vec::is_empty)
    })
}

/// Whether `fan`, which is there once something ran, has nothing but to-dos and what is done.
fn fan_is_done(v: Option<&Value>) -> bool {
    let done = |e: &Value| e["kind"] == "todo" || e.get("doneAt").is_some_and(|d| !d.is_null());
    match v {
        None | Some(Value::Null) => true,
        Some(v) => v.as_array().is_some_and(|all| all.iter().all(done)),
    }
}

fn in_flight(v: &Value) -> Option<InFlight> {
    let obj = v.as_object()?;
    let n = |k: &str| {
        obj.get(k)
            .and_then(Value::as_u64)
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
    };
    Some(InFlight {
        tasks: n("tasks"),
        queued: n("queued"),
        monitors: n("drainableMonitors"),
        kinds: obj
            .get("kinds")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .filter(|k| !k.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// `2026-11-30T21:42:11.123Z` (any RFC 3339 offset) → unix milliseconds; `None` before 1970 or
/// on anything else.
pub fn parse_iso_ms(s: &str) -> Option<u64> {
    let t = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok()
}

pub fn parse(text: &str) -> Option<JobState> {
    let v: Value = serde_json::from_str(text).ok()?;
    let obj = v.as_object()?;
    let s = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (shells, others_run) = fan(obj.get("fan"));
    Some(JobState {
        nothing_pending: nothing_in_flight(obj.get("inFlight")) && fan_is_done(obj.get("fan")),
        shells,
        others_run,
        detail: s("detail"),
        needs: s("needs"),
        result: (obj.get("output").and_then(|o| o.get("result")?.as_str()))
            .filter(|r| !r.trim().is_empty())
            .map(str::to_owned),
        color: s("color"),
        worktree_branch: s("worktreeBranch"),
        cli_version: s("cliVersion"),
        state: s("state"),
        tempo: s("tempo"),
        name: s("name"),
        updated_at: s("updatedAt").and_then(|t| parse_iso_ms(&t)),
        created_at: s("createdAt").and_then(|t| parse_iso_ms(&t)),
        cwd: s("cwd"),
        transcript: s("linkScanPath")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute()),
        session_id: s("sessionId"),
        resume_session_id: s("resumeSessionId"),
        former_ids: Vec::new(),
        in_flight: obj.get("inFlight").and_then(in_flight),
        respawn_flags: obj
            .get("respawnFlags")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        effort_env: obj
            .get("providerEnv")
            .and_then(|e| e.get("CLAUDE_CODE_EFFORT_LEVEL"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        queued_prompt: s("queuedPrompt").is_some(),
    })
}

impl JobState {
    /// Its shells, while a process of the session runs with `status`.
    pub fn background(&self, status: SessionStatus) -> Background {
        // Claude Code calls a session busy while only its shells run, too: `tempo` tells them
        // apart.
        let turn = match self.tempo.as_deref() {
            Some(tempo) => tempo == "active",
            None => status == SessionStatus::Busy,
        };
        let pending = self.in_flight.as_ref().is_some_and(|f| {
            let is_shell = |k: &str| k.contains("bash") || k.contains("shell");
            let wakes = f.kinds.iter().any(|k| is_wake_kind(k));
            f.queued > 0
                || f.monitors > 0
                // `tasks` counts the wake-ups too.
                || (f.tasks as usize > self.shells.len().max(1) && !wakes)
                || f.kinds.iter().any(|k| !is_wake_kind(k) && !is_shell(k))
        });
        Background {
            only_shells: !self.shells.is_empty() && !turn && !pending && !self.others_run,
            shells: self.shells.clone(),
        }
    }

    /// Whether it says outright that no turn runs and nothing is pending. Claude Code writes the
    /// whole file at once, and work that a turn started is in it before the turn ends. It also says
    /// so while a Stop hook runs, which may send the session on, and with a message in the
    /// session's queue: the one shows in `claude agents` (busy), the other in the transcript
    /// (docs/spikes.md).
    pub fn at_rest(&self) -> bool {
        self.tempo.as_deref() == Some("idle") && self.nothing_pending
    }

    /// Whether `id` is this job's session: its stable `sessionId`, the transcript it runs now,
    /// or one it ran before a move.
    pub fn names(&self, id: &str) -> bool {
        !id.is_empty()
            && (self.session_id.as_deref() == Some(id)
                || self.resume_session_id.as_deref() == Some(id)
                || self.former_ids.iter().any(|f| f == id))
    }
}

/// Of the jobs whose `sessionId` is `session_id` (`jobs`), the one it belongs to: the job whose
/// id begins it (Claude Code names a job after its session), else the smallest job id. Another
/// job naming the same id (a copy, a fork) is reported under the id `claude agents` lists it by.
pub fn owner<'a>(session_id: &str, jobs: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut all: Vec<&str> = jobs.collect();
    all.sort_unstable();
    all.iter()
        .copied()
        .find(|j| session_id.starts_with(j))
        .or_else(|| all.first().copied())
}

/// `None` when the file is absent, unreadable or not a JSON object.
pub fn read(config_dir: &Path, job_id: &str) -> Option<JobState> {
    let job = super::jobfiles::job_path(config_dir, job_id)?;
    let text = std::fs::read_to_string(job.join("state.json")).ok()?;
    let mut state = parse(&text)?;
    state.former_ids = super::jobfiles::former_ids(&job);
    Some(state)
}

/// `jobs/<id>/stateOrder`: the millisecond stamp Claude Code lists a session by inside its group.
pub fn read_order(config_dir: &Path, job_id: &str) -> Option<u64> {
    let job = super::jobfiles::job_path(config_dir, job_id)?;
    std::fs::read_to_string(job.join("stateOrder"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// When the session last reached done, failed or stopped, from the tail of `timeline.jsonl`
/// (timelines grow large, so only the last `TIMELINE_TAIL` bytes are read).
pub fn read_finished_at(config_dir: &Path, job_id: &str) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let job = super::jobfiles::job_path(config_dir, job_id)?;
    let mut file = std::fs::File::open(job.join("timeline.jsonl")).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TIMELINE_TAIL);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(TIMELINE_TAIL).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    // A tail read from mid-file starts inside a line: drop that fragment.
    let text = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    text.lines().rev().find_map(|line| {
        let v: Value = serde_json::from_str(line).ok()?;
        matches!(v.get("state")?.as_str()?, "done" | "failed" | "stopped")
            .then(|| parse_iso_ms(v.get("at")?.as_str()?))
            .flatten()
    })
}

const TIMELINE_TAIL: u64 = 256 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_shape() {
        let s = parse(
            r#"{"detail":"Editing foo.rs","needs":"Which branch?","color":"green",
                "worktreeBranch":"feat/x","cliVersion":"2.1.33","state":"blocked",
                "tempo":"active","other":{"nested":1}}"#,
        )
        .unwrap();
        assert_eq!(s.detail.as_deref(), Some("Editing foo.rs"));
        assert_eq!(s.needs.as_deref(), Some("Which branch?"));
        assert_eq!(s.result, None);
        let done = parse(r#"{"output":{"result":"Merged."}}"#).unwrap();
        assert_eq!(done.result.as_deref(), Some("Merged."));
        assert_eq!(s.color.as_deref(), Some("green"));
        assert_eq!(s.worktree_branch.as_deref(), Some("feat/x"));
        assert_eq!(s.cli_version.as_deref(), Some("2.1.33"));
        assert_eq!(s.state.as_deref(), Some("blocked"));
        assert_eq!(s.tempo.as_deref(), Some("active"));
    }

    #[test]
    fn a_job_is_at_rest_only_when_its_file_says_so() {
        let rest = serde_json::json!({"state": "working", "tempo": "idle", "fan": [],
            "inFlight": {"tasks": 0, "queued": 0, "kinds": [], "drainableMonitors": 0}});
        let at_rest = |v: &Value| parse(&v.to_string()).unwrap().at_rest();
        assert!(at_rest(&rest));
        let agent = |done: Value| serde_json::json!([{"kind": "agent", "id": "a", "doneAt": done}]);
        let mut ended = rest.clone();
        ended["fan"] = agent(5.into());
        assert!(at_rest(&ended));
        for (at, v) in [
            ("/tempo", "active".into()),
            ("/tempo", "blocked".into()),
            ("/tempo", Value::Null),
            ("/inFlight", Value::Null),
            ("/inFlight", serde_json::json!({})),
            (
                "/inFlight",
                serde_json::json!({"tasks": 0, "queued": 0, "kinds": []}),
            ),
            ("/inFlight/tasks", 1.into()),
            ("/inFlight/tasks", "0".into()),
            ("/inFlight/queued", 1.into()),
            ("/inFlight/drainableMonitors", 1.into()),
            ("/inFlight/kinds", serde_json::json!(["local_bash"])),
            ("/inFlight/kinds", serde_json::json!(["session_cron"])),
            ("/fan", agent(Value::Null)),
            ("/fan", serde_json::json!([{"kind": "shell"}])),
            ("/fan", serde_json::json!({})),
        ] {
            let mut job = rest.clone();
            *job.pointer_mut(at).unwrap() = v.clone();
            assert!(!at_rest(&job), "{at} {v}");
        }
    }

    #[test]
    fn in_flight_is_read_and_tolerates_missing_or_odd_fields() {
        let s = parse(
            r#"{"inFlight":{"tasks":3,"queued":1,"kinds":["local_bash","local_agent"],
                "drainableMonitors":0}}"#,
        )
        .unwrap();
        assert_eq!(
            s.in_flight,
            Some(InFlight {
                tasks: 3,
                queued: 1,
                monitors: 0,
                kinds: vec!["local_bash".into(), "local_agent".into()],
            })
        );
        // Older Claude Code leaves out drainableMonitors; junk entries are skipped.
        let s = parse(r#"{"inFlight":{"tasks":"x","kinds":["session_cron",4,""]}}"#).unwrap();
        assert_eq!(
            s.in_flight,
            Some(InFlight {
                kinds: vec!["session_cron".into()],
                ..InFlight::default()
            })
        );
        assert_eq!(parse(r#"{"inFlight":null}"#).unwrap().in_flight, None);
        assert_eq!(parse(r#"{"inFlight":[1]}"#).unwrap().in_flight, None);
    }

    #[test]
    fn running_shells_come_from_fan() {
        let s = parse(
            r#"{"fan":[
                {"id":"b1","kind":"shell","label":"./wait.sh","startedAt":1000},
                {"id":"b2","kind":"shell","label":"make","startedAt":1000,"doneAt":2000},
                {"id":"t1","kind":"todo","label":"Write it","startedAt":1000}]}"#,
        )
        .unwrap();
        let shell = Shell {
            id: "b1".into(),
            label: "./wait.sh".into(),
            started_at: 1000,
        };
        assert_eq!((s.shells, s.others_run), (vec![shell], false));
        let s = parse(r#"{"fan":[{"id":"a1","kind":"agent","label":"x","startedAt":1}]}"#);
        assert!(s.unwrap().others_run);
    }

    #[test]
    fn a_missing_or_odd_fan_is_no_shells() {
        for fan in [
            "null",
            "3",
            "{}",
            r#"[4,null,"x",{"kind":"shell","label":"no id","startedAt":1}]"#,
            r#"[{"id":"b1","kind":"shell","label":"no start"}]"#,
            r#"[{"id":7,"kind":"shell","startedAt":"soon"}]"#,
        ] {
            let s = parse(&format!(r#"{{"detail":"d","fan":{fan}}}"#)).unwrap();
            assert_eq!(s.shells, [], "{fan}");
            assert_eq!(s.detail.as_deref(), Some("d"), "{fan}");
        }
        assert_eq!(parse("{}").unwrap().shells, []);
    }

    #[test]
    fn only_shells_run_when_no_turn_does_and_nothing_else_is_pending() {
        const SHELL: &str = r#"{"id":"b1","kind":"shell","label":"x","startedAt":1}"#;
        let only = |status, tempo: &str, fan: &str, in_flight: &str| {
            let text = format!(r#"{{"tempo":"{tempo}","fan":[{fan}],"inFlight":{in_flight}}}"#);
            parse(&text).unwrap().background(status).only_shells
        };
        use SessionStatus::{Busy, Idle};
        let one = r#"{"tasks":1,"queued":0,"kinds":["local_bash"],"drainableMonitors":0}"#;
        assert!(only(Idle, "idle", SHELL, one));
        assert!(only(Idle, "idle", SHELL, "null"));
        // A wake-up is no work, and neither is a to-do.
        let cron = r#"{"tasks":2,"kinds":["local_bash","session_cron"]}"#;
        assert!(only(Idle, "idle", SHELL, cron));
        let todo = format!(r#"{SHELL},{{"id":"t","kind":"todo","label":"x","startedAt":1}}"#);
        assert!(only(Idle, "idle", &todo, one));

        // Claude Code 2.1.358 lists a session as busy while only its shell runs; `tempo` tells.
        assert!(only(Busy, "idle", SHELL, one));
        assert!(!only(Busy, "active", SHELL, one));
        assert!(!only(Busy, "", SHELL, one));
        assert!(!only(Idle, "active", SHELL, one));
        assert!(!only(Idle, "idle", "", one));
        let two = format!("{SHELL},{}", SHELL.replace("b1", "b2"));
        let both = r#"{"tasks":2,"kinds":["local_bash"]}"#;
        assert!(only(Idle, "idle", &two, both));
        assert!(!only(Idle, "idle", &two, &both.replace('2', "3")));
        let agent = format!(r#"{SHELL},{{"id":"a","kind":"agent","label":"x","startedAt":1}}"#);
        assert!(!only(Idle, "idle", &agent, one));
        for other in [
            r#"{"tasks":2,"kinds":["local_bash"]}"#,
            r#"{"tasks":2,"kinds":["local_bash","local_agent"]}"#,
            r#"{"tasks":1,"queued":1,"kinds":["local_bash"]}"#,
            r#"{"tasks":1,"kinds":["local_bash"],"drainableMonitors":1}"#,
        ] {
            assert!(!only(Idle, "idle", SHELL, other), "{other}");
        }
    }

    #[test]
    fn missing_null_and_wrongly_typed_fields_are_none() {
        let s = parse(r#"{"detail":5,"color":null,"needs":""}"#).unwrap();
        assert_eq!(s, JobState::default());
    }

    #[test]
    fn created_at_and_transcript() {
        let s = parse(r#"{"createdAt":"2026-11-30T21:42:11.123Z","linkScanPath":"/t/a.jsonl"}"#)
            .unwrap();
        assert_eq!(s.created_at, Some(1_796_074_931_123));
        assert_eq!(s.transcript, Some(PathBuf::from("/t/a.jsonl")));
        let s = parse(r#"{"createdAt":"yesterday","linkScanPath":"rel/a.jsonl"}"#).unwrap();
        assert_eq!((s.created_at, s.transcript), (None, None));
    }

    #[test]
    fn iso_parsing() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(
            parse_iso_ms("2026-11-30T22:42:11+01:00"),
            Some(1_796_074_931_000)
        );
        assert_eq!(parse_iso_ms("1969-12-31T23:59:59Z"), None);
        assert_eq!(parse_iso_ms(""), None);
    }

    #[test]
    fn garbage_is_none() {
        assert!(parse("not json").is_none());
        assert!(parse("[1,2]").is_none());
        assert!(parse("").is_none());
    }

    #[test]
    fn read_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("jobs/abc");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("state.json"), r#"{"detail":"hi"}"#).unwrap();
        assert_eq!(
            read(dir.path(), "abc").unwrap().detail.as_deref(),
            Some("hi")
        );
        assert!(read(dir.path(), "missing").is_none());
        assert!(read(dir.path(), "../abc").is_none());
        std::fs::write(job.join("state.json"), "\u{0}garbage").unwrap();
        assert!(read(dir.path(), "abc").is_none());
    }

    #[test]
    fn name_and_updated_at() {
        let s = parse(r#"{"name":"renamed","updatedAt":"2026-11-30T21:42:11.123Z"}"#).unwrap();
        assert_eq!(s.name.as_deref(), Some("renamed"));
        assert_eq!(s.updated_at, Some(1_796_074_931_123));
    }

    #[test]
    fn state_order_is_a_number_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let job = dir.path().join("jobs/abc");
        std::fs::create_dir_all(&job).unwrap();
        assert_eq!(read_order(dir.path(), "abc"), None);
        std::fs::write(job.join("stateOrder"), "1795967480220\n").unwrap();
        assert_eq!(read_order(dir.path(), "abc"), Some(1_795_967_480_220));
        std::fs::write(job.join("stateOrder"), "soon").unwrap();
        assert_eq!(read_order(dir.path(), "abc"), None);
        assert_eq!(read_order(dir.path(), "../abc"), None);
    }

    fn timeline(dir: &Path, body: &str) {
        let job = dir.join("jobs/abc");
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(job.join("timeline.jsonl"), body).unwrap();
    }

    #[test]
    fn finished_at_is_the_last_terminal_entry() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_finished_at(dir.path(), "abc"), None);
        timeline(
            dir.path(),
            concat!(
                r#"{"at":"1970-01-01T00:00:01Z","state":"done","text":"x"}"#,
                "\n",
                r#"{"at":"1970-01-01T00:00:02Z","state":"stopped","text":"x"}"#,
                "\n",
                r#"{"at":"1970-01-01T00:00:03Z","state":"working","text":"x"}"#,
                "\nnot json\n",
            ),
        );
        assert_eq!(read_finished_at(dir.path(), "abc"), Some(2000));
        timeline(
            dir.path(),
            r#"{"at":"1970-01-01T00:00:03Z","state":"working"}"#,
        );
        assert_eq!(read_finished_at(dir.path(), "abc"), None);
    }

    #[test]
    fn finished_at_reads_only_the_tail_of_a_big_timeline() {
        let dir = tempfile::tempdir().unwrap();
        let filler = format!(
            r#"{{"at":"1970-01-01T00:00:09Z","state":"working","text":"{}"}}"#,
            "w".repeat(1000)
        );
        let mut body = String::from("{\"at\":\"1970-01-01T00:00:05Z\",\"state\":\"done\"}\n");
        for _ in 0..400 {
            body.push_str(&filler);
            body.push('\n');
        }
        timeline(dir.path(), &body);
        // The only terminal entry is outside the tail window.
        assert_eq!(read_finished_at(dir.path(), "abc"), None);
    }
}
