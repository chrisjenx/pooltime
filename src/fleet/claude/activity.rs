//! What a session is really doing ([`Activity`]), read from more than Claude Code's `state`.
//!
//! `claude agents` keeps calling a session `working` while it only waits: for subagents or
//! background shells it started, for a scheduled wake-up (`CronCreate`, `/loop`), or for nothing
//! at all. The signals, all internal to Claude Code and so read defensively:
//!
//! - `status` from `claude agents --json`: `busy` while a turn runs, `idle`, `waiting`; absent
//!   once the process has exited.
//! - `tempo` from `state.json`: `active`, `idle`, `blocked`.
//! - `inFlight` from `state.json`: pending task count and kinds. `session_cron` is a scheduled
//!   wake-up; `local_agent` (subagents), `local_bash` (background shells), `mcp_task` and any
//!   kind this build does not know are work still running.
//! - how long ago the transcript was last written.

use crate::fleet::proto::{Activity, ActivityKind, SessionState, SessionStatus};

use super::state::JobState;

/// A working session whose transcript has been quiet this long, with nothing running or
/// scheduled, is idle.
pub const IDLE_AFTER_MS: u64 = 90_000;

/// Whether an `inFlight` kind only wakes the session up later rather than doing work now.
pub fn is_wake_kind(kind: &str) -> bool {
    let k = kind.to_ascii_lowercase();
    k.contains("cron") || k.contains("wake") || k.contains("schedul")
}

/// Singular and plural words for a kind of background work.
fn noun(kind: &str) -> (&'static str, &'static str) {
    let k = kind.to_ascii_lowercase();
    if k.contains("agent") && k.contains("remote") {
        ("remote agent", "remote agents")
    } else if k.contains("agent") {
        ("subagent", "subagents")
    } else if k.contains("bash") || k.contains("shell") {
        ("background shell", "background shells")
    } else if k.contains("mcp") {
        ("MCP task", "MCP tasks")
    } else if k.contains("monitor") {
        ("monitor", "monitors")
    } else if k.contains("workflow") {
        ("workflow", "workflows")
    } else {
        ("background task", "background tasks")
    }
}

fn count(n: u32, (one, many): (&str, &str)) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The activity of a session, or `None` where `state` already says it all (needs input,
/// finished without a wake-up) or nothing is known beyond it.
///
/// `transcript_ms` is when the transcript was last written (unix milliseconds).
pub fn derive(
    state: SessionState,
    status: Option<SessionStatus>,
    job: Option<&JobState>,
    transcript_ms: Option<u64>,
    now_ms: u64,
) -> Option<Activity> {
    let alive = status.is_some();
    let quiet_since = transcript_ms.filter(|t| now_ms.saturating_sub(*t) >= IDLE_AFTER_MS);
    let recent = transcript_ms.is_some() && quiet_since.is_none();
    let in_flight = job.and_then(|j| j.in_flight.as_ref());
    let kinds: &[String] = in_flight.map_or(&[], |f| &f.kinds);
    let (wake, work): (Vec<&String>, Vec<&String>) = kinds.iter().partition(|k| is_wake_kind(k));
    let tasks = in_flight.map_or(0, |f| f.tasks);
    let monitors = in_flight.map_or(0, |f| f.monitors);
    let tempo = job.and_then(|j| j.tempo.as_deref());

    let make = |kind, label: String, since| {
        Some(Activity {
            kind,
            label,
            wake: None,
            since,
        })
    };
    let scheduled = || {
        make(
            ActivityKind::Scheduled,
            "next wake-up scheduled".to_owned(),
            transcript_ms,
        )
    };

    match state {
        SessionState::Blocked | SessionState::Failed | SessionState::Stopped => None,
        // Finished for now, but it wakes itself up again (a session-scoped cron dies with the
        // process, so only a live one counts).
        SessionState::Done => {
            if alive && !wake.is_empty() && work.is_empty() {
                scheduled()
            } else {
                None
            }
        }
        SessionState::Working | SessionState::Unknown => {
            if job.is_none() {
                // No job file: only the documented status to go on.
                return match status {
                    Some(SessionStatus::Busy) => make(ActivityKind::Active, "working".into(), None),
                    Some(SessionStatus::Idle) if !recent => {
                        make(ActivityKind::Idle, "idle".into(), quiet_since)
                    }
                    _ => None,
                };
            }
            if !alive {
                return (!recent).then(|| Activity {
                    kind: ActivityKind::Idle,
                    label: "not running".into(),
                    wake: None,
                    since: transcript_ms,
                });
            }
            if status == Some(SessionStatus::Busy) || tempo == Some("active") {
                return make(ActivityKind::Active, "working".into(), None);
            }
            if tempo == Some("blocked") {
                return make(
                    ActivityKind::Idle,
                    "waiting for input".into(),
                    transcript_ms,
                );
            }
            if !work.is_empty() || (kinds.is_empty() && tasks > 0) || monitors > 0 {
                let mut label = background_label(&work, tasks, wake.len(), monitors);
                if !wake.is_empty() {
                    label.push_str(" · wake-up scheduled");
                }
                return make(ActivityKind::Background, label, None);
            }
            if !wake.is_empty() {
                return scheduled();
            }
            if recent {
                return make(ActivityKind::Active, "working".into(), None);
            }
            make(ActivityKind::Idle, "idle".into(), transcript_ms)
        }
    }
}

/// `waiting on 3 subagents`, `waiting on 2 background tasks (subagent, background shell)`.
fn background_label(work: &[&String], tasks: u32, wake: usize, monitors: u32) -> String {
    // `tasks` counts every pending task, wake-ups included.
    let n = (tasks as usize).saturating_sub(wake).max(work.len()) as u32;
    let mut nouns: Vec<(&str, &str)> = Vec::new();
    for k in work {
        let w = noun(k);
        if !nouns.contains(&w) {
            nouns.push(w);
        }
    }
    let mut parts = Vec::new();
    match nouns.as_slice() {
        [] if n > 0 => parts.push(count(n, ("background task", "background tasks"))),
        [] => {}
        [one] => parts.push(count(n.max(1), *one)),
        many => parts.push(format!(
            "{} ({})",
            count(n, ("background task", "background tasks")),
            many.iter().map(|(s, _)| *s).collect::<Vec<_>>().join(", ")
        )),
    }
    if monitors > 0 {
        parts.push(count(monitors, ("monitor", "monitors")));
    }
    format!("waiting on {}", parts.join(" + "))
}

/// Words for when a cron expression fires, in the machine's local time: `daily 08:17`,
/// `weekdays 09:17, 13:17, 17:17`; anything less plain stays `cron <expr>`.
pub fn describe_cron(expr: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    if let [min, hours, "*", "*", dow] = fields.as_slice() {
        let hours: Vec<&str> = hours.split(',').collect();
        if plain(min) && hours.iter().all(|h| plain(h)) {
            let when = match *dow {
                "*" => Some("daily"),
                "1-5" | "MON-FRI" | "mon-fri" => Some("weekdays"),
                "0,6" | "6,0" | "SAT,SUN" | "sat,sun" => Some("weekends"),
                _ => None,
            };
            let m: u32 = min.parse().unwrap_or(0);
            let times: Vec<String> = hours
                .iter()
                .map(|h| format!("{:02}:{m:02}", h.parse::<u32>().unwrap_or(0)))
                .collect();
            if let Some(when) = when {
                return format!("{when} {}", times.join(", "));
            }
        }
    }
    if let [min, "*", "*", "*", "*"] = fields.as_slice() {
        if let Some(step) = min.strip_prefix("*/").filter(|s| plain(s)) {
            return format!("every {step} min");
        }
        if plain(min) {
            return format!("hourly at :{:02}", min.parse::<u32>().unwrap_or(0));
        }
    }
    format!("cron {}", fields.join(" "))
}

/// The label of a scheduled session once its schedule is known.
pub fn scheduled_label(cron: &str) -> String {
    format!("next wake-up {}", describe_cron(cron))
}

const CRON_CREATE_MARK: &[u8] = br#""name":"CronCreate""#;

/// The cron expression of a `CronCreate` tool call on a transcript line, if it has one.
pub fn cron_create(line: &[u8]) -> Option<String> {
    if !line
        .windows(CRON_CREATE_MARK.len())
        .any(|w| w == CRON_CREATE_MARK)
    {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(line).ok()?;
    v.get("message")?
        .get("content")?
        .as_array()?
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
        .filter(|b| b.get("name").and_then(|t| t.as_str()) == Some("CronCreate"))
        .find_map(|b| {
            let c = b.get("input")?.get("cron")?.as_str()?.trim();
            (!c.is_empty() && c.len() <= 100).then(|| c.to_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::claude::state;
    use ActivityKind::*;
    use SessionState::{Blocked, Done, Failed, Working};
    use SessionStatus::{Busy, Idle as StIdle, Waiting};

    const NOW: u64 = 10_000_000;

    /// A `state.json` shaped like the ones Claude Code writes (trimmed to the fields read).
    fn job(state: &str, tempo: &str, tasks: u32, queued: u32, kinds: &[&str]) -> JobState {
        let body = serde_json::json!({
            "state": state, "tempo": tempo, "updatedAt": "2026-12-12T10:00:00.000Z",
            "inFlight": {"tasks": tasks, "queued": queued, "kinds": kinds, "drainableMonitors": 0},
            "selfWake": kinds.contains(&"session_cron"),
        });
        state::parse(&body.to_string()).unwrap()
    }

    fn kind_label(a: Option<Activity>) -> Option<(ActivityKind, String)> {
        a.map(|a| (a.kind, a.label))
    }

    fn quiet(secs: u64) -> Option<u64> {
        Some(NOW - secs * 1000)
    }

    #[test]
    fn parked_on_a_cron_is_scheduled_not_working() {
        // The owner's example: `"status":"idle","state":"working"`, tempo idle, one session_cron.
        let j = job("working", "idle", 1, 0, &["session_cron"]);
        let a = derive(Working, Some(StIdle), Some(&j), quiet(138), NOW).unwrap();
        assert_eq!(a.kind, Scheduled);
        assert_eq!(a.label, "next wake-up scheduled");
        assert_eq!(a.since, quiet(138));
        // Even when the transcript was written a moment ago (the turn that set it up).
        let a = derive(Working, Some(StIdle), Some(&j), quiet(5), NOW).unwrap();
        assert_eq!(a.kind, Scheduled);
    }

    #[test]
    fn a_running_turn_is_active() {
        let j = job("working", "active", 0, 0, &[]);
        assert_eq!(
            kind_label(derive(Working, Some(Busy), Some(&j), quiet(1), NOW)),
            Some((Active, "working".into()))
        );
        // tempo active outranks a stale status, and in-flight work during a turn.
        let j = job("working", "active", 3, 1, &["local_bash", "local_agent"]);
        let a = derive(Working, Some(StIdle), Some(&j), quiet(600), NOW).unwrap();
        assert_eq!((a.kind, a.since), (Active, None));
    }

    #[test]
    fn background_work_says_what_it_waits_on() {
        let j = job("working", "idle", 3, 0, &["local_agent"]);
        assert_eq!(
            kind_label(derive(Working, Some(StIdle), Some(&j), quiet(600), NOW)),
            Some((Background, "waiting on 3 subagents".into()))
        );
        let j = job("working", "idle", 3, 1, &["local_bash", "local_agent"]);
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), quiet(600), NOW)
                .unwrap()
                .label,
            "waiting on 3 background tasks (background shell, subagent)"
        );
        let j = job("working", "idle", 1, 0, &["mcp_task"]);
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), quiet(2400), NOW)
                .unwrap()
                .label,
            "waiting on 1 MCP task"
        );
        // Work plus a wake-up: the work counts, the cron is mentioned.
        let j = job("working", "idle", 2, 0, &["local_agent", "session_cron"]);
        assert_eq!(
            kind_label(derive(Working, Some(StIdle), Some(&j), quiet(600), NOW)),
            Some((
                Background,
                "waiting on 1 subagent · wake-up scheduled".into()
            ))
        );
    }

    #[test]
    fn unknown_kinds_and_bare_counts_are_background_never_idle() {
        let j = job("working", "idle", 1, 0, &["teleport_job"]);
        assert_eq!(
            kind_label(derive(Working, Some(StIdle), Some(&j), quiet(900), NOW)),
            Some((Background, "waiting on 1 background task".into()))
        );
        let j = job("working", "idle", 2, 0, &[]);
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), quiet(900), NOW)
                .unwrap()
                .kind,
            Background
        );
        let mut j = job("working", "idle", 0, 0, &[]);
        j.in_flight.as_mut().unwrap().monitors = 2;
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), quiet(900), NOW)
                .unwrap()
                .label,
            "waiting on 2 monitors"
        );
        assert!(is_wake_kind("session_cron"));
        assert!(is_wake_kind("scheduled_wakeup"));
        assert!(!is_wake_kind("local_agent"));
    }

    #[test]
    fn nothing_running_is_idle_once_the_transcript_goes_quiet() {
        let j = job("working", "idle", 0, 0, &[]);
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), quiet(30), NOW)
                .unwrap()
                .kind,
            Active,
            "a moment between steps"
        );
        let a = derive(Working, Some(StIdle), Some(&j), quiet(91), NOW).unwrap();
        assert_eq!((a.kind, a.label.as_str()), (Idle, "idle"));
        assert_eq!(a.since, quiet(91));
        // No transcript to go on: idle.
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), None, NOW)
                .unwrap()
                .kind,
            Idle
        );
        // A queued message alone does not make it busy.
        let j = job("working", "idle", 0, 1, &[]);
        assert_eq!(
            derive(Working, Some(StIdle), Some(&j), quiet(900), NOW)
                .unwrap()
                .kind,
            Idle
        );
    }

    #[test]
    fn a_question_pending_under_working_is_not_spinning() {
        let j = job("working", "blocked", 0, 0, &[]);
        assert_eq!(
            kind_label(derive(Working, Some(Waiting), Some(&j), quiet(190), NOW)),
            Some((Idle, "waiting for input".into()))
        );
    }

    #[test]
    fn blocked_and_finished_keep_their_state() {
        let j = job("blocked", "blocked", 1, 0, &["mcp_task"]);
        assert_eq!(derive(Blocked, Some(Waiting), Some(&j), None, NOW), None);
        let j = job("done", "idle", 1, 0, &["mcp_task"]);
        assert_eq!(derive(Done, Some(StIdle), Some(&j), quiet(760), NOW), None);
        let j = job("done", "idle", 0, 1, &[]);
        assert_eq!(derive(Done, None, Some(&j), quiet(9999), NOW), None);
        assert_eq!(derive(Failed, Some(StIdle), None, None, NOW), None);
    }

    #[test]
    fn done_with_a_live_cron_is_scheduled() {
        let j = job("done", "idle", 1, 0, &["session_cron"]);
        let a = derive(Done, Some(StIdle), Some(&j), quiet(2296), NOW).unwrap();
        assert_eq!(a.kind, Scheduled);
        // The process is gone: its session cron went with it.
        assert_eq!(derive(Done, None, Some(&j), quiet(2296), NOW), None);
    }

    #[test]
    fn exited_process_and_missing_job_file() {
        let j = job("working", "idle", 1, 0, &["local_agent"]);
        assert_eq!(
            kind_label(derive(Working, None, Some(&j), quiet(900), NOW)),
            Some((Idle, "not running".into()))
        );
        assert_eq!(derive(Working, None, Some(&j), quiet(5), NOW), None);
        // Degraded: status only.
        assert_eq!(
            derive(Working, Some(Busy), None, None, NOW).unwrap().kind,
            Active
        );
        assert_eq!(
            derive(Working, Some(StIdle), None, quiet(900), NOW)
                .unwrap()
                .kind,
            Idle
        );
        assert_eq!(derive(Working, Some(StIdle), None, quiet(5), NOW), None);
        assert_eq!(derive(Working, None, None, None, NOW), None);
    }

    #[test]
    fn cron_words() {
        assert_eq!(describe_cron("17 8 * * *"), "daily 08:17");
        assert_eq!(
            describe_cron("17 9,13,17 * * 1-5"),
            "weekdays 09:17, 13:17, 17:17"
        );
        assert_eq!(describe_cron("*/5 * * * *"), "every 5 min");
        assert_eq!(describe_cron("7 * * * *"), "hourly at :07");
        assert_eq!(describe_cron("0 9 1 * *"), "cron 0 9 1 * *");
        assert_eq!(describe_cron("0  9 * * 2"), "cron 0 9 * * 2");
        assert_eq!(scheduled_label("17 8 * * *"), "next wake-up daily 08:17");
    }

    #[test]
    fn cron_create_lines() {
        let line = serde_json::json!({
            "type": "assistant",
            "message": {"content": [
                {"type": "text", "text": "scheduling"},
                {"type": "tool_use", "name": "CronCreate", "id": "t1",
                 "input": {"cron": "23 8,11 * * *", "prompt": "check the PR", "recurring": true}}
            ]}
        })
        .to_string();
        assert_eq!(
            cron_create(line.as_bytes()).as_deref(),
            Some("23 8,11 * * *")
        );
        let other = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"echo \"name\":\"CronCreate\""}}]}}"#;
        assert_eq!(cron_create(other.as_bytes()), None);
        assert_eq!(cron_create(b"not json \"name\":\"CronCreate\""), None);
    }
}
