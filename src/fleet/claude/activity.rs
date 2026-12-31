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

/// What [`derive`] reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct Signals<'a> {
    /// Claude Code's state (`claude agents`, else `state.json`).
    pub state: Option<SessionState>,
    /// `status` from `claude agents`; `None` once the process has exited.
    pub status: Option<SessionStatus>,
    pub job: Option<&'a JobState>,
    /// When the transcript was last written (unix milliseconds).
    pub transcript_ms: Option<u64>,
    /// When the process started (unix milliseconds).
    pub started_ms: Option<u64>,
    pub now_ms: u64,
}

/// The activity of a session, or `None` where its state already says it all (needs input,
/// finished without a wake-up) or nothing is known beyond it.
pub fn derive(sig: Signals<'_>) -> Option<Activity> {
    let Signals {
        state,
        status,
        job,
        transcript_ms,
        started_ms,
        now_ms,
    } = sig;
    let alive = status.is_some();
    let quiet_for = |t: u64| now_ms.saturating_sub(t);
    let recent = transcript_ms.is_some_and(|t| quiet_for(t) < IDLE_AFTER_MS)
        // Just started and no transcript yet: it is getting going.
        || (transcript_ms.is_none() && started_ms.is_some_and(|t| quiet_for(t) < IDLE_AFTER_MS));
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
            since,
            ..Activity::default()
        })
    };
    // Pending background work (subagents, shells, MCP tasks such as a CI watch, kinds this build
    // does not know) is work however quiet the transcript is.
    let has_work = !work.is_empty() || (kinds.is_empty() && tasks > 0) || monitors > 0;
    let background = || {
        let label = background_label(&work, tasks, !wake.is_empty(), monitors);
        Some(Activity {
            kind: ActivityKind::Background,
            label: if wake.is_empty() {
                label
            } else {
                format!("{label} · {PENDING_WAKE}")
            },
            wake_pending: !wake.is_empty(),
            ..Activity::default()
        })
    };
    let scheduled = || {
        Some(Activity {
            kind: ActivityKind::Scheduled,
            label: format!("next {PENDING_WAKE}"),
            since: transcript_ms,
            wake_pending: true,
            ..Activity::default()
        })
    };

    match state.unwrap_or(SessionState::Unknown) {
        SessionState::Blocked | SessionState::Failed | SessionState::Stopped => None,
        // Finished its turn. Background work it started (subagents, shells, MCP tasks) still
        // counts as work: Claude Code says `done` while they run. Otherwise it is scheduled when
        // it wakes itself up again (a session-scoped cron dies with the process, so only a live
        // one counts), or simply finished.
        SessionState::Done => {
            if !alive {
                None
            } else if has_work {
                background()
            } else if !wake.is_empty() {
                scheduled()
            } else {
                None
            }
        }
        SessionState::Working | SessionState::Unknown => {
            // Waiting for an answer: that is needs input, whatever else is pending.
            if status == Some(SessionStatus::Waiting) || tempo == Some("blocked") {
                return None;
            }
            if job.is_none() {
                // No job file: only the documented status to go on.
                return match status {
                    Some(SessionStatus::Busy) => make(ActivityKind::Active, "working".into(), None),
                    Some(SessionStatus::Idle) if !recent => {
                        make(ActivityKind::Idle, "idle".into(), transcript_ms)
                    }
                    _ => None,
                };
            }
            if !alive {
                return (!recent).then(|| Activity {
                    kind: ActivityKind::Idle,
                    label: "not running".into(),
                    since: transcript_ms,
                    ..Activity::default()
                });
            }
            if status == Some(SessionStatus::Busy) || tempo == Some("active") {
                return make(ActivityKind::Active, "working".into(), None);
            }
            if has_work {
                return background();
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

/// An activity that has only these.
pub fn plain(kind: ActivityKind, label: &str, since: Option<u64>) -> Activity {
    Activity {
        kind,
        label: label.to_owned(),
        since,
        ..Activity::default()
    }
}

/// The state pooltime reports for a session: Claude Code's, except that a live session it calls
/// `blocked` while it sits idle (not at a prompt) with only a wake-up pending is `done`. That is
/// a cron or loop session whose tick ended on something it waits for elsewhere ("still awaiting
/// your answers" on a Slack thread, say): its next tick runs by itself, so it is scheduled, not
/// waiting for you. What it waits on stays in `needs`.
pub fn seen_state(
    state: SessionState,
    status: Option<SessionStatus>,
    job: Option<&JobState>,
) -> SessionState {
    if state != SessionState::Blocked || status != Some(SessionStatus::Idle) {
        return state;
    }
    let Some(f) = job.and_then(|j| j.in_flight.as_ref()) else {
        return state;
    };
    let only_wakes = !f.kinds.is_empty() && f.kinds.iter().all(|k| is_wake_kind(k));
    if only_wakes && f.monitors == 0 {
        SessionState::Done
    } else {
        state
    }
}

/// What a session waiting on a wake-up says until its schedule is known.
pub const PENDING_WAKE: &str = "wake-up scheduled";

/// `waiting on 3 subagents`, `waiting on 2 background tasks (subagent, background shell)`.
/// With a wake-up also pending the count is left out: `tasks` counts every cron while `kinds`
/// names `session_cron` once, so the work's share is unknown.
fn background_label(work: &[&String], tasks: u32, wake: bool, monitors: u32) -> String {
    let n = (!wake).then(|| tasks.max(work.len() as u32));
    let words = |w: (&str, &str)| match n {
        Some(n) => count(n.max(1), w),
        None => w.1.to_owned(),
    };
    let mut nouns: Vec<(&str, &str)> = Vec::new();
    for k in work {
        let w = noun(k);
        if !nouns.contains(&w) {
            nouns.push(w);
        }
    }
    let generic = ("background task", "background tasks");
    let mut parts = Vec::new();
    match nouns.as_slice() {
        [] if tasks > 0 => parts.push(words(generic)),
        [] => {}
        [one] => parts.push(words(*one)),
        many => parts.push(format!(
            "{} ({})",
            words(generic),
            many.iter().map(|(s, _)| *s).collect::<Vec<_>>().join(", ")
        )),
    }
    if monitors > 0 {
        parts.push(count(monitors, ("monitor", "monitors")));
    }
    format!("waiting on {}", parts.join(" + "))
}

/// Name the schedule of a session waiting on a wake-up, from its latest live `CronCreate`.
pub fn add_schedule(a: &mut Activity, cron: &str) {
    if !a.wake_pending {
        return;
    }
    a.wake = Some(cron.to_owned());
    let named = scheduled_label(cron);
    a.label = match a.label.strip_suffix(PENDING_WAKE) {
        Some(work) if a.kind == ActivityKind::Background => format!("{work}{named}"),
        _ => named,
    };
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

/// The crons a session has scheduled and not cancelled, followed through its transcript:
/// a `CronCreate` counts once its result names the job, a `CronDelete` removes that job, and a
/// call that failed counts for nothing.
#[derive(Debug, Default)]
pub struct CronTracker {
    /// Calls whose result has not been read yet, by tool use id.
    pending: Vec<(String, Call)>,
    /// Live crons, oldest first.
    live: Vec<LiveCron>,
    /// It paces itself with `ScheduleWakeup`, and hasn't ended that.
    loops: bool,
    /// When a live cron runs out, by its id: Claude Code drops it then without a word.
    ends: std::collections::HashMap<String, u64>,
}

/// A cron a session scheduled and has not cancelled, as its `CronCreate` call asked for it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LiveCron {
    /// The job id, when the call's result named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub cron: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default = "yes")]
    pub recurring: bool,
    /// Kept in the project's `.claude/scheduled_tasks.json` rather than only in the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub durable: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug)]
enum Call {
    Create(LiveCron),
    Delete(String),
}

/// Calls and crons remembered per transcript.
const CRON_MAX: usize = 32;

impl CronTracker {
    /// The latest live cron's expression.
    pub fn current(&self) -> Option<&str> {
        self.live.last().map(|c| c.cron.as_str())
    }

    /// Whether it has a live cron or paces itself. One that fired already may count.
    pub fn any(&self) -> bool {
        self.loops || !self.live.is_empty()
    }

    /// When a repeating one is to run next after `last`, the time of the last sign of it. Not one kept in the
    /// project's file: another session there may run that.
    pub fn next_run(&self, last: u64) -> Option<u64> {
        let its = |c: &&LiveCron| c.recurring && !c.durable;
        let newest = self.live.iter().rposition(|c| its(&c));
        let next = |(i, c): (usize, &LiveCron)| {
            let at = super::cron::next_slot(&c.cron, last)?;
            let ends = c.id.as_ref().and_then(|id| self.ends.get(id));
            // One that ran out counts until another took its place.
            (ends.is_none_or(|e| at <= *e) || Some(i) == newest).then_some(at)
        };
        let live = self.live.iter().enumerate().filter(|(_, c)| its(c));
        live.filter_map(next).min()
    }

    /// The live crons, oldest first.
    pub fn live_jobs(&self) -> Vec<LiveCron> {
        self.live.clone()
    }

    /// Read one transcript line.
    pub fn feed(&mut self, line: &[u8]) {
        let has = |m: &[u8]| line.windows(m.len()).any(|w| w == m);
        let call = [
            &b"\"CronCreate\""[..],
            b"\"CronDelete\"",
            b"\"ScheduleWakeup\"",
        ]
        .into_iter()
        .any(has);
        let result = !self.pending.is_empty()
            && has(b"\"tool_result\"")
            && self.pending.iter().any(|(id, _)| has(id.as_bytes()));
        if !call && !result {
            return;
        }
        let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
            return;
        };
        let Some(blocks) = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
        else {
            return;
        };
        let text = |b: &serde_json::Value, k: &str| {
            b.get(k)
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        };
        for b in blocks {
            match b.get("type").and_then(|t| t.as_str()) {
                Some("tool_use") => {
                    let (Some(id), Some(input)) = (text(b, "id"), b.get("input")) else {
                        continue;
                    };
                    let call = match b.get("name").and_then(|t| t.as_str()) {
                        Some("CronCreate") => {
                            text(input, "cron").filter(|c| c.len() <= 100).map(|cron| {
                                let flag = |k: &str| input.get(k).and_then(|f| f.as_bool());
                                Call::Create(LiveCron {
                                    id: None,
                                    cron,
                                    prompt: input
                                        .get("prompt")
                                        .and_then(|p| p.as_str())
                                        .unwrap_or_default()
                                        .to_owned(),
                                    // Claude Code's default: a recurring job.
                                    recurring: flag("recurring").unwrap_or(true),
                                    durable: flag("durable").unwrap_or(false),
                                })
                            })
                        }
                        Some("CronDelete") => text(input, "id").map(Call::Delete),
                        Some("ScheduleWakeup") => {
                            let stop = input.get("stop").and_then(|s| s.as_bool());
                            self.loops = stop != Some(true);
                            None
                        }
                        _ => None,
                    };
                    if let Some(call) = call {
                        self.pending.push((id, call));
                        if self.pending.len() > CRON_MAX {
                            self.pending.remove(0);
                        }
                    }
                }
                Some("tool_result") => {
                    let Some(use_id) = text(b, "tool_use_id") else {
                        continue;
                    };
                    let Some(i) = self.pending.iter().position(|(id, _)| *id == use_id) else {
                        continue;
                    };
                    let (_, call) = self.pending.remove(i);
                    let body = result_text(b.get("content"));
                    let failed = b.get("is_error").and_then(|e| e.as_bool()) == Some(true)
                        || body.starts_with("<tool_use_error>")
                        || body.to_ascii_lowercase().starts_with("error");
                    if failed {
                        continue;
                    }
                    // The job id: from the structured result, else the text
                    // (`Scheduled recurring job 0c0a8e34 (…)`, `Cancelled job 0c0a8e34.`).
                    let job = v
                        .get("toolUseResult")
                        .and_then(|r| r.get("id"))
                        .and_then(|i| i.as_str())
                        .map(str::to_owned)
                        .or_else(|| job_id_in(&body));
                    // Whoever changes its schedules knows of one that ran out before that.
                    if let Some(at) = super::transcript::written_at(line) {
                        let ends = &self.ends;
                        let end = |c: &LiveCron| ends.get(c.id.as_ref()?).copied();
                        self.live.retain(|c| end(c).is_none_or(|e| e > at));
                    }
                    match call {
                        Call::Create(mut cron) => {
                            let age = v.pointer("/toolUseResult/maxAgeMs");
                            let age = age.and_then(|a| a.as_f64()).map(|a| a as u64);
                            let made = super::transcript::written_at(line);
                            if let (Some(id), Some(age), Some(made)) = (&job, age, made) {
                                self.ends.insert(id.clone(), made.saturating_add(age));
                            }
                            cron.id = job;
                            self.live.push(cron);
                            if self.live.len() > CRON_MAX {
                                self.live.remove(0);
                            }
                        }
                        Call::Delete(id) => {
                            let gone = job.unwrap_or(id);
                            match self
                                .live
                                .iter()
                                .position(|c| c.id.as_deref() == Some(&gone))
                            {
                                Some(i) => {
                                    self.live.remove(i);
                                }
                                // A job whose id was never read: forget the oldest such.
                                None => {
                                    if let Some(i) = self.live.iter().position(|c| c.id.is_none()) {
                                        self.live.remove(i);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn result_text(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.trim().to_owned(),
        Some(serde_json::Value::Array(a)) => a
            .iter()
            .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_owned(),
        _ => String::new(),
    }
}

/// The word after `job ` in a cron tool's answer.
fn job_id_in(text: &str) -> Option<String> {
    let rest = &text[text.find("job ")? + 4..];
    let id: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fleet::claude::state;
    use ActivityKind::*;
    use SessionState::{Blocked, Done, Failed, Working};
    use SessionStatus::{Busy, Idle as StIdle, Waiting};

    const NOW: u64 = 100_000_000;

    /// A `state.json` shaped like the ones Claude Code writes (trimmed to the fields read).
    fn job(state: &str, tempo: &str, tasks: u32, queued: u32, kinds: &[&str]) -> JobState {
        let body = serde_json::json!({
            "state": state, "tempo": tempo, "updatedAt": "2026-12-12T10:00:00.000Z",
            "inFlight": {"tasks": tasks, "queued": queued, "kinds": kinds, "drainableMonitors": 0},
            "selfWake": kinds.contains(&"session_cron"),
        });
        state::parse(&body.to_string()).unwrap()
    }

    fn quiet(secs: u64) -> Option<u64> {
        Some(NOW - secs * 1000)
    }

    /// The activity of a session whose transcript was last written `transcript` seconds ago.
    fn of(
        state: SessionState,
        status: Option<SessionStatus>,
        job: Option<&JobState>,
        transcript: Option<u64>,
    ) -> Option<Activity> {
        derive(Signals {
            state: Some(state),
            status,
            job,
            transcript_ms: transcript.and_then(quiet),
            started_ms: quiet(86_400),
            now_ms: NOW,
        })
    }

    fn kind_label(a: Option<Activity>) -> Option<(ActivityKind, String)> {
        a.map(|a| (a.kind, a.label))
    }

    #[test]
    fn parked_on_a_cron_is_scheduled_not_working() {
        // For example `"status":"idle","state":"working"`, tempo idle, one session_cron.
        let j = job("working", "idle", 1, 0, &["session_cron"]);
        let a = of(Working, Some(StIdle), Some(&j), Some(138)).unwrap();
        assert_eq!(
            (a.kind, a.label.as_str()),
            (Scheduled, "next wake-up scheduled")
        );
        assert!(a.wake_pending);
        assert_eq!(a.since, quiet(138));
        // Even when the transcript was written a moment ago (the turn that set it up).
        let a = of(Working, Some(StIdle), Some(&j), Some(5)).unwrap();
        assert_eq!(a.kind, Scheduled);
    }

    #[test]
    fn waiting_for_an_answer_is_left_to_needs_input() {
        // Claude Code's status `waiting` (what the server pushes "needs input" for), with a cron
        // pending too, and tempo blocked under working.
        let j = job("working", "idle", 1, 0, &["session_cron"]);
        assert_eq!(of(Working, Some(Waiting), Some(&j), Some(600)), None);
        let j = job("working", "blocked", 0, 0, &[]);
        assert_eq!(of(Working, Some(StIdle), Some(&j), Some(190)), None);
        assert_eq!(of(Working, Some(Waiting), None, Some(900)), None);
    }

    #[test]
    fn a_running_turn_is_active() {
        let j = job("working", "active", 0, 0, &[]);
        assert_eq!(
            kind_label(of(Working, Some(Busy), Some(&j), Some(1))),
            Some((Active, "working".into()))
        );
        // tempo active outranks a stale status, and in-flight work during a turn.
        let j = job("working", "active", 3, 1, &["local_bash", "local_agent"]);
        let a = of(Working, Some(StIdle), Some(&j), Some(600)).unwrap();
        assert_eq!((a.kind, a.since), (Active, None));
    }

    #[test]
    fn a_session_just_started_without_a_transcript_is_active() {
        let j = job("working", "idle", 0, 0, &[]);
        let at = |started_s: u64| {
            derive(Signals {
                state: Some(Working),
                status: Some(StIdle),
                job: Some(&j),
                transcript_ms: None,
                started_ms: quiet(started_s),
                now_ms: NOW,
            })
            .unwrap()
            .kind
        };
        assert_eq!(at(10), Active);
        assert_eq!(at(120), Idle);
    }

    #[test]
    fn background_work_says_what_it_waits_on() {
        let j = job("working", "idle", 3, 0, &["local_agent"]);
        assert_eq!(
            kind_label(of(Working, Some(StIdle), Some(&j), Some(600))),
            Some((Background, "waiting on 3 subagents".into()))
        );
        let j = job("working", "idle", 3, 1, &["local_bash", "local_agent"]);
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), Some(600))
                .unwrap()
                .label,
            "waiting on 3 background tasks (background shell, subagent)"
        );
        // Subagents and shells stay background however long the transcript is quiet.
        let j = job("working", "idle", 1, 0, &["local_bash"]);
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), Some(7200))
                .unwrap()
                .kind,
            Background
        );
        // Work plus crons: no count (each cron is a task, the kind is named once).
        let j = job("working", "idle", 3, 0, &["local_agent", "session_cron"]);
        let a = of(Working, Some(StIdle), Some(&j), Some(600)).unwrap();
        assert_eq!(
            (a.kind, a.label.as_str(), a.wake_pending),
            (Background, "waiting on subagents · wake-up scheduled", true)
        );
    }

    #[test]
    fn mcp_tasks_are_background_however_quiet() {
        // An MCP task (a CI watch, say) can run for hours without the transcript moving.
        let j = job("working", "idle", 1, 0, &["mcp_task"]);
        assert_eq!(
            kind_label(of(Working, Some(StIdle), Some(&j), Some(600))),
            Some((Background, "waiting on 1 MCP task".into()))
        );
        assert_eq!(
            kind_label(of(Working, Some(StIdle), Some(&j), Some(4 * 3600))),
            Some((Background, "waiting on 1 MCP task".into()))
        );
    }

    #[test]
    fn unknown_kinds_and_bare_counts_are_background() {
        let j = job("working", "idle", 1, 0, &["teleport_job"]);
        assert_eq!(
            kind_label(of(Working, Some(StIdle), Some(&j), Some(900))),
            Some((Background, "waiting on 1 background task".into()))
        );
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), Some(3700))
                .unwrap()
                .kind,
            Background
        );
        let j = job("working", "idle", 2, 0, &[]);
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), Some(900)).unwrap().kind,
            Background
        );
        let mut j = job("working", "idle", 0, 0, &[]);
        j.in_flight.as_mut().unwrap().monitors = 2;
        let a = of(Working, Some(StIdle), Some(&j), Some(9000)).unwrap();
        assert_eq!(
            (a.kind, a.label.as_str()),
            (Background, "waiting on 2 monitors")
        );
        assert!(is_wake_kind("session_cron"));
        assert!(is_wake_kind("scheduled_wakeup"));
        assert!(!is_wake_kind("local_agent"));
    }

    #[test]
    fn nothing_running_is_idle_once_the_transcript_goes_quiet() {
        let j = job("working", "idle", 0, 0, &[]);
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), Some(30)).unwrap().kind,
            Active,
            "a moment between steps"
        );
        let a = of(Working, Some(StIdle), Some(&j), Some(91)).unwrap();
        assert_eq!((a.kind, a.label.as_str()), (Idle, "idle"));
        assert_eq!(a.since, quiet(91));
        // No transcript, started long ago: idle.
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), None).unwrap().kind,
            Idle
        );
        // A queued message alone does not make it busy.
        let j = job("working", "idle", 0, 1, &[]);
        assert_eq!(
            of(Working, Some(StIdle), Some(&j), Some(900)).unwrap().kind,
            Idle
        );
    }

    #[test]
    fn blocked_and_finished_keep_their_state() {
        let j = job("blocked", "blocked", 1, 0, &["mcp_task"]);
        assert_eq!(of(Blocked, Some(Waiting), Some(&j), None), None);
        // Finished with nothing pending: no activity, it is simply done.
        let j = job("done", "idle", 0, 0, &[]);
        assert_eq!(of(Done, Some(StIdle), Some(&j), Some(760)), None);
        let j = job("done", "idle", 0, 1, &[]);
        assert_eq!(of(Done, None, Some(&j), Some(9999)), None);
        assert_eq!(of(Failed, Some(StIdle), None, None), None);
    }

    #[test]
    fn a_cron_session_ending_its_tick_on_a_question_is_done_not_blocked() {
        // A watcher on a 10-minute cron ends each tick with "still awaiting your answers" (asked
        // elsewhere, in Slack say): Claude Code says blocked, but the process sits idle, not at a
        // prompt, and the next tick runs by itself.
        let j = job("blocked", "blocked", 1, 0, &["session_cron"]);
        assert_eq!(seen_state(Blocked, Some(StIdle), Some(&j)), Done);
        let a = of(
            seen_state(Blocked, Some(StIdle), Some(&j)),
            Some(StIdle),
            Some(&j),
            Some(30),
        );
        assert_eq!(a.unwrap().kind, Scheduled);
    }

    #[test]
    fn a_real_question_stays_blocked() {
        let cron = job("blocked", "blocked", 1, 0, &["session_cron"]);
        // At a prompt (a permission or a question in the terminal), cron or not.
        assert_eq!(seen_state(Blocked, Some(Waiting), Some(&cron)), Blocked);
        // The process is gone, and its session cron with it: nothing will ask again.
        assert_eq!(seen_state(Blocked, None, Some(&cron)), Blocked);
        // No wake-up pending.
        let j = job("blocked", "blocked", 0, 0, &[]);
        assert_eq!(seen_state(Blocked, Some(StIdle), Some(&j)), Blocked);
        // Work still running besides the wake-up: what it asked may be about that work.
        let j = job("blocked", "blocked", 2, 0, &["session_cron", "local_agent"]);
        assert_eq!(seen_state(Blocked, Some(StIdle), Some(&j)), Blocked);
        // No job file: nothing to tell a wake-up by.
        assert_eq!(seen_state(Blocked, Some(StIdle), None), Blocked);
        // Other states pass through.
        assert_eq!(seen_state(Working, Some(StIdle), Some(&cron)), Working);
        assert_eq!(seen_state(Done, Some(StIdle), Some(&cron)), Done);
    }

    #[test]
    fn done_with_a_live_cron_is_scheduled() {
        let j = job("done", "idle", 1, 0, &["session_cron"]);
        let a = of(Done, Some(StIdle), Some(&j), Some(2296)).unwrap();
        assert_eq!(a.kind, Scheduled);
        // Other work pending too: that is work, with the wake-up noted.
        let j = job("done", "idle", 2, 0, &["session_cron", "mcp_task"]);
        let a = of(Done, Some(StIdle), Some(&j), Some(60)).unwrap();
        assert_eq!(a.kind, Background);
        assert!(a.wake_pending);
        // The process is gone: its session cron went with it.
        assert_eq!(of(Done, None, Some(&j), Some(2296)), None);
    }

    #[test]
    fn done_with_background_work_is_still_working() {
        // Claude Code says `done` when a turn ends, while the subagents, shells and MCP tasks
        // that turn started keep running.
        for kinds in [
            &["local_bash"][..],
            &["local_agent"],
            &["mcp_task"],
            &["local_bash", "local_agent"],
        ] {
            let j = job("done", "idle", 3, 0, kinds);
            let a = of(Done, Some(StIdle), Some(&j), Some(4 * 3600)).unwrap();
            assert_eq!(a.kind, Background, "{kinds:?}");
            assert!(!a.wake_pending);
        }
        // A bare count from a build that names no kinds is work too.
        let j = job("done", "idle", 2, 0, &[]);
        assert_eq!(
            of(Done, Some(StIdle), Some(&j), Some(60)).unwrap().kind,
            Background
        );
        // The process is gone: nothing it started is running.
        let j = job("done", "idle", 3, 0, &["local_agent"]);
        assert_eq!(of(Done, None, Some(&j), Some(60)), None);
    }

    #[test]
    fn exited_process_and_missing_job_file() {
        let j = job("working", "idle", 1, 0, &["local_agent"]);
        assert_eq!(
            kind_label(of(Working, None, Some(&j), Some(900))),
            Some((Idle, "not running".into()))
        );
        assert_eq!(of(Working, None, Some(&j), Some(5)), None);
        // Degraded: status only.
        assert_eq!(of(Working, Some(Busy), None, None).unwrap().kind, Active);
        assert_eq!(
            of(Working, Some(StIdle), None, Some(900)).unwrap().kind,
            Idle
        );
        assert_eq!(of(Working, Some(StIdle), None, Some(5)), None);
        assert_eq!(of(Working, None, None, None), None);
    }

    #[test]
    fn the_schedule_is_named_once_known() {
        let j = job("working", "idle", 1, 0, &["session_cron"]);
        let mut a = of(Working, Some(StIdle), Some(&j), Some(600)).unwrap();
        add_schedule(&mut a, "17 8 * * *");
        assert_eq!(a.label, "next wake-up daily 08:17");
        assert_eq!(a.wake.as_deref(), Some("17 8 * * *"));
        let j = job("working", "idle", 2, 0, &["local_agent", "session_cron"]);
        let mut a = of(Working, Some(StIdle), Some(&j), Some(600)).unwrap();
        add_schedule(&mut a, "17 8 * * *");
        assert_eq!(a.label, "waiting on subagents · next wake-up daily 08:17");
        // Nothing pending: untouched.
        let j = job("working", "idle", 0, 0, &[]);
        let mut a = of(Working, Some(StIdle), Some(&j), Some(600)).unwrap();
        add_schedule(&mut a, "17 8 * * *");
        assert_eq!((a.label.as_str(), a.wake), ("idle", None));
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

    /// Transcript lines of cron tool calls and their answers, shaped like Claude Code's.
    pub(crate) mod lines {
        use serde_json::json;

        pub fn create(use_id: &str, cron: &str) -> String {
            json!({"type": "assistant", "message": {"content": [
                {"type": "text", "text": "scheduling"},
                {"type": "tool_use", "name": "CronCreate", "id": use_id,
                 "input": {"cron": cron, "prompt": "check the PR", "recurring": true}}
            ]}})
            .to_string()
        }

        pub fn delete(use_id: &str, job: &str) -> String {
            json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "name": "CronDelete", "id": use_id, "input": {"id": job}}
            ]}})
            .to_string()
        }

        /// The answer; `structured` adds the `toolUseResult` newer Claude Code writes.
        pub fn result(use_id: &str, text: &str, job: Option<&str>, error: bool) -> String {
            let mut v = json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": use_id, "content": text}
            ]}});
            if error {
                v["message"]["content"][0]["is_error"] = json!(true);
            }
            if let Some(job) = job {
                v["toolUseResult"] = json!({"id": job, "humanSchedule": "x", "recurring": true});
            }
            v.to_string()
        }
    }

    fn feed(t: &mut CronTracker, ls: &[String]) {
        for l in ls {
            t.feed(l.as_bytes());
        }
    }

    #[test]
    fn a_schedule_that_ran_out_gives_way_to_a_newer_one() {
        use lines::*;
        let start = 1_800_000_000_000;
        let made = |use_id: &str, job: &str| {
            let mut v: serde_json::Value =
                serde_json::from_str(&result(use_id, "ok", Some(job), false)).unwrap();
            v["timestamp"] = "2027-01-15T08:00:00.000Z".into();
            v["toolUseResult"]["maxAgeMs"] = (3600 * 1000).into();
            v.to_string()
        };
        let mut t = CronTracker::default();
        feed(&mut t, &[create("u1", "*/10 * * * *"), made("u1", "aaaa")]);
        let minute = 60_000;
        assert_eq!(t.next_run(start), Some(start + 10 * minute));
        // Nothing runs it any more, and nothing else does: that is a run that is missed.
        let late = start + 120 * minute;
        assert_eq!(t.next_run(late), Some(late + 10 * minute));
        feed(
            &mut t,
            &[
                create("u2", "0 0 * * *"),
                result("u2", "ok", Some("bbbb"), false),
            ],
        );
        assert!(t.next_run(late).unwrap() > late + 20 * minute);
        assert_eq!(t.next_run(start), Some(start + 10 * minute), "both run");
        // The newer one is cancelled later: the old one doesn't come back.
        let mut gone: serde_json::Value =
            serde_json::from_str(&result("u3", "ok", Some("bbbb"), false)).unwrap();
        gone["timestamp"] = "2027-01-15T12:00:00.000Z".into();
        feed(&mut t, &[delete("u3", "bbbb"), gone.to_string()]);
        assert_eq!(t.next_run(late), None);
    }

    #[test]
    fn cron_tracker_keeps_prompt_and_recurring() {
        use lines::*;
        let mut t = CronTracker::default();
        let once = serde_json::json!({"type": "assistant", "message": {"content": [
            {"type": "tool_use", "name": "CronCreate", "id": "u2",
             "input": {"cron": "*/2 * * * *", "prompt": "say TOCK", "recurring": false,
                       "durable": true}}
        ]}})
        .to_string();
        feed(
            &mut t,
            &[
                create("u1", "* * * * *"),
                result(
                    "u1",
                    "Scheduled recurring job 8570e969.",
                    Some("8570e969"),
                    false,
                ),
                once,
                result("u2", "Scheduled one-shot job 8a662eff.", None, false),
            ],
        );
        assert_eq!(
            t.live_jobs(),
            vec![
                LiveCron {
                    id: Some("8570e969".into()),
                    cron: "* * * * *".into(),
                    prompt: "check the PR".into(),
                    recurring: true,
                    durable: false,
                },
                LiveCron {
                    id: Some("8a662eff".into()),
                    cron: "*/2 * * * *".into(),
                    prompt: "say TOCK".into(),
                    recurring: false,
                    durable: true,
                },
            ]
        );
        assert_eq!(t.current(), Some("*/2 * * * *"));
        // Read back without `recurring`: Claude Code's default, recurring.
        let back: LiveCron = serde_json::from_str(r#"{"cron":"* * * * *"}"#).unwrap();
        assert!(back.recurring);
        assert!(!back.durable);
    }

    #[test]
    fn crons_are_followed_through_create_delete_and_errors() {
        use lines::*;
        let mut t = CronTracker::default();
        // A call without its answer yet does not count.
        feed(&mut t, &[create("u1", "0 7 * * *")]);
        assert_eq!(t.current(), None);
        feed(
            &mut t,
            &[result(
                "u1",
                "Scheduled recurring job aaaa1111 (0 7 * * *).",
                Some("aaaa1111"),
                false,
            )],
        );
        assert_eq!(t.current(), Some("0 7 * * *"));
        // Recreated under a new schedule (ids only in the text, as older Claude Code writes).
        feed(
            &mut t,
            &[
                delete("u2", "aaaa1111"),
                result("u2", "Cancelled job aaaa1111.", None, false),
                create("u3", "17 8 * * *"),
                result(
                    "u3",
                    "Scheduled recurring job bbbb2222 (17 8 * * *).",
                    None,
                    false,
                ),
            ],
        );
        assert_eq!(t.current(), Some("17 8 * * *"));
        // A failed create counts for nothing.
        feed(
            &mut t,
            &[
                create("u4", "bad cron"),
                result(
                    "u4",
                    "<tool_use_error>Invalid cron</tool_use_error>",
                    None,
                    true,
                ),
            ],
        );
        assert_eq!(t.current(), Some("17 8 * * *"));
        // Deleting the last one leaves none.
        feed(
            &mut t,
            &[
                delete("u5", "bbbb2222"),
                result("u5", "Cancelled job bbbb2222.", None, false),
            ],
        );
        assert_eq!(t.current(), None);
        // A lookalike in a shell command is not a call.
        t.feed(br#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","id":"u6","input":{"command":"echo \"CronCreate\""}}]}}"#);
        assert_eq!(t.current(), None);
    }
}
