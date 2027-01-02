//! Made-up sessions on made-up machines. What is true of them is kept here in one place; each
//! machine tells the real fleet server of its own, and does what the server asks, as an agent does
//! (`src/fleet/agent`): an answer goes to the dialog it names or is refused, words that name none
//! go to whatever is open, and nothing is delivered twice under one id.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pooltime::fleet::dialog::DialogAnswer;
use pooltime::fleet::proto::{
    capability, Activity, ActivityKind, Command, CommandResult, Load, MachineReport, MoveStep,
    Moving, PermissionPrompt, QueuedCommand, SessionInfo, SessionState, SessionStatus,
    ANSWERED_FIRST, AT_PROMPT, MOVED_ON, NO_HOOK, PROTOCOL_VERSION, VERSION_HEADER,
};
use pooltime::fleet::server::auth::{JoinCode, Role};
use pooltime::fleet::tls;
use pooltime::fleet::transcript::{Block, TranscriptEntry, TranscriptPage, TranscriptPush};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::fleet_agent::Server;

pub(crate) const OPTIONS: [&str; 2] = ["Alpha", "Beta"];

/// What a session stands at.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum At {
    Working,
    /// Its turn is over.
    Done,
    /// `n` questions, in a dialog whose call is `id`. `hook`: one waits beside it. `written`: the
    /// conversation has the call.
    Question {
        id: String,
        n: usize,
        hook: bool,
        written: bool,
    },
    Plan {
        id: String,
    },
    Prompt {
        id: String,
    },
    Stopped,
}

/// Something the session was given by a view.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct Given {
    pub send_id: Option<String>,
    pub text: String,
    /// The dialog that took it; none: a message.
    pub dialog: Option<String>,
    /// It named that dialog. Otherwise it was words that happened to meet it.
    pub meant: bool,
}

pub(crate) struct Session {
    pub info: SessionInfo,
    pub machine: String,
    pub at: At,
    pub rows: Vec<TranscriptEntry>,
    /// Words it has and reads once it gets to them.
    pub queue: Vec<String>,
    pub given: Vec<Given>,
    /// A wake-up is to come.
    pub scheduled: bool,
    /// Off every list for now (between the machines of a move).
    pub away: bool,
    /// Its machine goes on reporting a hook for a question that is over.
    pub stale_hook: bool,
    /// When it asked its last question.
    asked_at: u64,
}

#[derive(Default)]
pub(crate) struct State {
    pub sessions: BTreeMap<String, Session>,
    /// Machines that say nothing now.
    pub silent: BTreeSet<String>,
    /// Machines whose next result is lost on its way.
    pub lose_result: BTreeSet<String>,
    /// Which conversations each machine was asked to follow, and up to where it told of them.
    watched: BTreeMap<(String, String), usize>,
    calls: u64,
    reports: u64,
    /// Its machines' load stays the same, so nothing but the sessions changes the list.
    pub quiet: bool,
}

pub(crate) struct World {
    state: Mutex<State>,
    changed: Notify,
}

fn now_ms() -> u64 {
    pooltime::util::now_ms()
}

fn iso(ms: u64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).unwrap();
    t.format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

pub(crate) fn question(i: usize) -> String {
    format!("Which one is it, number {i}?")
}

impl Session {
    /// What was said in it, as a screen shows it.
    pub(crate) fn texts(&self) -> Vec<&str> {
        let blocks = self.rows.iter().flat_map(|r| &r.blocks);
        blocks
            .filter_map(|b| match b {
                Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .filter(|t| !t.starts_with("[Request interrupted"))
            .collect()
    }

    fn row(&mut self, role: &str, blocks: Vec<Block>, queued: bool) {
        let n = self.rows.len() as u64;
        self.rows.push(TranscriptEntry {
            offset: n * 100,
            uuid: format!("{}-{n}", self.info.session_id),
            at: Some(iso(now_ms())),
            role: role.into(),
            blocks,
            queued,
            ..Default::default()
        });
    }

    pub(crate) fn says(&mut self, text: &str) {
        let text = text.to_owned();
        self.row(
            "assistant",
            vec![Block::Text {
                text,
                truncated: false,
            }],
            false,
        );
    }

    fn hears(&mut self, text: &str, queued: bool) {
        let text = text.to_owned();
        self.row(
            "user",
            vec![Block::Text {
                text,
                truncated: false,
            }],
            queued,
        );
    }

    fn result(&mut self, id: &str, text: &str, is_error: bool) {
        let block = Block::ToolResult {
            tool_use_id: id.into(),
            text: text.into(),
            is_error,
            images: 0,
            agent_id: None,
            truncated: false,
        };
        self.row("user", vec![block], false);
    }

    fn questions(n: usize) -> Value {
        let options: Vec<Value> = OPTIONS.iter().map(|o| json!({"label": o})).collect();
        let all: Vec<Value> = (0..n)
            .map(|i| json!({"question": question(i), "header": format!("Q{i}"), "multiSelect": false, "options": options}))
            .collect();
        json!({ "questions": all })
    }

    /// Words it reads now: those that waited, and then works on.
    fn read_queue(&mut self, queued: bool) {
        for text in std::mem::take(&mut self.queue) {
            self.hears(&text, queued);
        }
        self.at = At::Working;
    }

    /// The dialog or prompt it stands at is over with `said` as its result.
    fn over(&mut self, said: &str, is_error: bool) {
        match self.at.clone() {
            At::Question { id, n, written, .. } => {
                let call = id.replace("unwritten:", "toolu_");
                if !written {
                    self.asks(&call, n);
                }
                self.result(&call, said, is_error);
            }
            At::Plan { id } => self.result(&id, said, is_error),
            _ => {}
        }
        self.read_queue(true);
    }

    fn asks(&mut self, id: &str, n: usize) {
        let block = Block::ToolUse {
            id: id.into(),
            name: "AskUserQuestion".into(),
            input: Self::questions(n),
            truncated: false,
        };
        self.row("assistant", vec![block], false);
    }

    fn answered(n: usize, by: impl Fn(usize) -> String) -> String {
        let all: Vec<String> = (0..n)
            .map(|i| format!("\"{}\"=\"{}\"", question(i), by(i)))
            .collect();
        format!("User has answered your questions: {}. You can now continue with the user's answers in mind.", all.join(", "))
    }

    /// The row its machine reports, as `claude::list`, `agent::dialogs` and `agent::prompts` make it.
    fn listed(&self) -> SessionInfo {
        let mut s = self.info.clone();
        s.activity = None;
        let asks = |s: &mut SessionInfo, waiting_for: &str, needs: String| {
            s.state = SessionState::Blocked;
            s.status = Some(SessionStatus::Waiting);
            s.waiting_for = Some(waiting_for.into());
            s.needs = Some(needs);
        };
        match &self.at {
            At::Working => {
                s.state = SessionState::Working;
                s.status = Some(SessionStatus::Busy);
            }
            At::Done => {
                s.state = SessionState::Done;
                s.status = Some(SessionStatus::Idle);
                s.activity = self.scheduled.then(|| Activity {
                    kind: ActivityKind::Scheduled,
                    label: "next wake-up daily 08:17".into(),
                    ..Default::default()
                });
            }
            At::Stopped => {
                s.state = SessionState::Stopped;
                s.status = None;
            }
            At::Question {
                id,
                n,
                hook,
                written,
            } => {
                let options = OPTIONS.join(" / ");
                asks(
                    &mut s,
                    "input needed",
                    format!("answer: {} ({options})", question(0)),
                );
                s.dialog = Some(id.clone());
                s.dialog_hook = hook.then(|| id.clone());
                if !written {
                    let mut q = Self::questions(*n);
                    q["tool_use_id"] = json!(id);
                    q["at"] = json!(self.asked_at);
                    s.question = Some(serde_json::from_value(q).unwrap());
                }
            }
            At::Plan { id: _ } => asks(&mut s, "permission prompt", "approve ExitPlanMode".into()),
            At::Prompt { id } => {
                asks(&mut s, "permission prompt", "approve Bash: git push".into());
                s.prompt_hooks = vec![id.clone()];
            }
        }
        if self.stale_hook {
            (s.dialog_hook).get_or_insert_with(|| "toolu_over".into());
        }
        s
    }
}

impl World {
    pub(crate) fn new() -> Arc<World> {
        Arc::new(World {
            state: Mutex::default(),
            changed: Notify::new(),
        })
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn tell(&self) {
        self.changed.notify_waiters();
    }

    pub(crate) fn add(&self, id: &str, machine: &str) {
        let info = SessionInfo {
            session_id: id.into(),
            job_id: format!("job-{id}"),
            name: format!("Task {id}"),
            cwd: "/work/app".into(),
            project: "acme/app".into(),
            kind: "background".into(),
            created_at: Some(now_ms()),
            started_at: Some(now_ms()),
            ..Default::default()
        };
        let mut s = Session {
            info,
            machine: machine.into(),
            at: At::Working,
            rows: Vec::new(),
            queue: Vec::new(),
            given: Vec::new(),
            scheduled: false,
            away: false,
            stale_hook: false,
            asked_at: 0,
        };
        s.hears("Do the task", false);
        s.says("On it.");
        self.state().sessions.insert(id.into(), s);
        self.tell();
    }

    /// Change session `id`, and let its machine say so.
    pub(crate) fn with<T>(&self, id: &str, change: impl FnOnce(&mut Session) -> T) -> Option<T> {
        let out = self.state().sessions.get_mut(id).map(change);
        self.tell();
        out
    }

    fn call_id(&self, what: &str) -> String {
        let mut s = self.state();
        s.calls += 1;
        format!("{what}{}", s.calls)
    }

    /// It works or is done: it can ask something, one thing at a time.
    fn free(&self, id: &str) -> bool {
        let st = self.state();
        (st.sessions.get(id)).is_some_and(|s| matches!(s.at, At::Working | At::Done) && !s.away)
    }

    pub(crate) fn ask(&self, id: &str, n: usize, hook: bool, written: bool) -> Option<String> {
        if !self.free(id) {
            return None;
        }
        let call = self.call_id(if written { "toolu_" } else { "unwritten:" });
        self.with(id, |s| {
            s.asked_at = now_ms();
            if written {
                s.asks(&call, n);
            }
            s.at = At::Question {
                id: call.clone(),
                n,
                hook,
                written,
            };
        });
        Some(call)
    }

    pub(crate) fn plan(&self, id: &str) -> Option<String> {
        if !self.free(id) {
            return None;
        }
        let call = self.call_id("toolu_plan");
        self.with(id, |s| {
            let block = Block::ToolUse {
                id: call.clone(),
                name: "ExitPlanMode".into(),
                input: json!({"plan": "1. Do it"}),
                truncated: false,
            };
            s.row("assistant", vec![block], false);
            s.at = At::Plan { id: call.clone() };
        });
        Some(call)
    }

    pub(crate) fn prompt(&self, id: &str) -> Option<String> {
        if !self.free(id) {
            return None;
        }
        let call = self.call_id("prompt");
        self.with(id, |s| s.at = At::Prompt { id: call.clone() });
        Some(call)
    }

    /// What it stands at is answered in the session itself.
    pub(crate) fn answer_there(&self, id: &str) {
        self.with(id, |s| match s.at.clone() {
            At::Question { n, .. } => s.over(&Session::answered(n, |_| OPTIONS[1].into()), false),
            At::Plan { .. } => s.over("User has approved your plan.", false),
            At::Prompt { .. } => s.read_queue(true),
            _ => {}
        });
    }

    pub(crate) fn interrupt(&self, id: &str) {
        self.with(id, |s| {
            let asked = !matches!(s.at, At::Working | At::Done | At::Stopped);
            if asked {
                s.over("The user doesn't want to proceed with this tool use.", true);
            }
            if s.at == At::Working {
                s.hears("[Request interrupted by user]", false);
                s.at = At::Done;
            }
        });
    }

    pub(crate) fn finish(&self, id: &str) {
        self.with(id, |s| {
            if s.at == At::Working {
                s.says("All done.");
                s.at = At::Done;
            }
        });
    }

    pub(crate) fn work(&self, id: &str) {
        self.with(id, |s| {
            if s.at == At::Done {
                s.hears("Carry on", false);
                s.at = At::Working;
            }
        });
    }

    pub(crate) fn stop(&self, id: &str) {
        self.with(id, |s| {
            if !matches!(s.at, At::Working | At::Done | At::Stopped) {
                s.over("It was stopped.", true);
            }
            s.at = At::Stopped;
        });
    }

    /// Take the session to `to`, as a move does: its row says so, it is gone for a moment, and is back
    /// there under the same id. A dialog doesn't survive it.
    pub(crate) async fn move_to(&self, id: &str, to: &str, gap: Duration) {
        let from = self.with(id, |s| {
            s.info.moving = Some(Moving {
                move_id: "m0123456789abcdef".into(),
                to: to.into(),
                from: s.machine.clone(),
                step: MoveStep::Requested,
                detail: None,
                error: None,
                started_at: iso(now_ms()),
            });
            s.machine.clone()
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.with(id, |s| {
            if !matches!(s.at, At::Done | At::Stopped) {
                s.over("The move ended it.", true);
                s.at = At::Done;
            }
            s.away = true;
        });
        tokio::time::sleep(gap).await;
        self.with(id, |s| {
            s.away = false;
            s.machine = to.into();
            s.info.moving = None;
            s.info.moved_from = from;
            s.hears("You run on another machine now.", false);
            s.says("I go on here.");
        });
    }

    fn report(&self, machine: &str) -> MachineReport {
        let mut s = self.state();
        s.reports += u64::from(!s.quiet);
        let caps = [
            capability::REPLY,
            capability::REPLY_ONCE,
            capability::STOP,
            capability::REMOVE,
            capability::RENAME,
            capability::PIN,
            capability::PEEK,
            capability::TRANSCRIPT,
            capability::DIALOG_ANSWERS,
            capability::SHOWN_ANSWERS,
            capability::PROMPT_ANSWERS,
            capability::MOVE,
        ];
        MachineReport {
            protocol: PROTOCOL_VERSION,
            machine: machine.into(),
            load: Load {
                load1: Some(s.reports as f64),
                ..Default::default()
            },
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            sessions: s
                .sessions
                .values()
                .filter(|s| s.machine == machine && !s.away)
                .map(Session::listed)
                .collect(),
            ..Default::default()
        }
    }

    fn page(
        s: &Session,
        before: Option<u64>,
        after: Option<u64>,
        limit: Option<u32>,
    ) -> TranscriptPage {
        let end = s.rows.len() as u64 * 100;
        let limit = limit.unwrap_or(60) as usize;
        if let Some(a) = after.filter(|a| *a <= end) {
            let from = (a / 100) as usize;
            return TranscriptPage {
                entries: s.rows[from..].to_vec(),
                after: end,
                ..Default::default()
            };
        }
        let to = before.map_or(s.rows.len(), |b| (b / 100) as usize);
        let from = to.saturating_sub(limit);
        TranscriptPage {
            entries: s.rows[from..to].to_vec(),
            before: (from > 0).then_some(from as u64 * 100),
            after: end,
            reset: after.is_some(),
            ..Default::default()
        }
    }

    /// Words of a view that came to session `s`.
    fn take(
        s: &mut Session,
        text: &str,
        dialog: Option<&str>,
        send_id: Option<&str>,
    ) -> CommandResult {
        let ok = || CommandResult {
            ok: true,
            ..Default::default()
        };
        if send_id.is_some() && s.given.iter().any(|g| g.send_id.as_deref() == send_id) {
            return ok();
        }
        let mut given = Given {
            send_id: send_id.map(str::to_owned),
            text: text.into(),
            dialog: None,
            meant: dialog.is_some_and(|d| !d.is_empty()),
        };
        let open = match &s.at {
            At::Question { id, n, .. } => Some((id.clone(), *n)),
            At::Plan { id } => Some((id.clone(), 0)),
            _ => None,
        };
        match (dialog, open) {
            (Some(d), open) if !d.is_empty() && open.as_ref().is_none_or(|(id, _)| id != d) => {
                return CommandResult::err(MOVED_ON);
            }
            (Some(""), Some(_)) => return CommandResult::err(MOVED_ON),
            // A plan takes no words that don't name it.
            (None, Some(_)) if matches!(s.at, At::Plan { .. }) => {
                return CommandResult::err(AT_PROMPT);
            }
            (_, Some((id, n))) => {
                given.dialog = Some(id);
                let said = match n {
                    0 if text.starts_with("Yes") => "User has approved your plan.".to_owned(),
                    0 => text.to_owned(),
                    n => Session::answered(n, |i| if i == 0 { text.into() } else { String::new() }),
                };
                s.over(&said, false);
            }
            (_, None) if matches!(s.at, At::Prompt { .. }) => return CommandResult::err(AT_PROMPT),
            (_, None) => {
                s.queue.push(text.into());
                let working = s.at == At::Working;
                s.read_queue(working);
            }
        }
        s.given.push(given);
        ok()
    }

    fn answer(
        s: &mut Session,
        dialog: &str,
        answers: &[DialogAnswer],
        send_id: Option<&str>,
    ) -> CommandResult {
        if send_id.is_some() && s.given.iter().any(|g| g.send_id.as_deref() == send_id) {
            return CommandResult {
                ok: true,
                ..Default::default()
            };
        }
        let At::Question { id, n, hook, .. } = s.at.clone() else {
            let had = s.given.iter().any(|g| g.dialog.as_deref() == Some(dialog));
            return CommandResult::err(if had { ANSWERED_FIRST } else { MOVED_ON });
        };
        if id != dialog {
            return CommandResult::err(MOVED_ON);
        }
        if !hook {
            return CommandResult::err(NO_HOOK);
        }
        let by = |i: usize| {
            answers.get(i).map_or(String::new(), |a| {
                a.picked
                    .iter()
                    .cloned()
                    .chain(a.words.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        };
        s.over(&Session::answered(n, by), false);
        s.given.push(Given {
            send_id: send_id.map(str::to_owned),
            text: by(0),
            dialog: Some(id),
            meant: true,
        });
        CommandResult {
            ok: true,
            ..Default::default()
        }
    }

    fn serve(&self, machine: &str, c: &Command) -> CommandResult {
        let ok = || CommandResult {
            ok: true,
            ..Default::default()
        };
        let mut st = self.state();
        let State {
            sessions, watched, ..
        } = &mut *st;
        let mine = |sessions: &'_ mut BTreeMap<String, Session>, id: &str| -> bool {
            sessions
                .get(id)
                .is_some_and(|s| s.machine == machine && !s.away)
        };
        let gone = || CommandResult::err("no such session here");
        let id = match c {
            Command::Reply { session_id, .. }
            | Command::Answer { session_id, .. }
            | Command::Transcript { session_id, .. }
            | Command::TranscriptWatch { session_id, .. }
            | Command::Prompts { session_id }
            | Command::AnswerPrompt { session_id, .. }
            | Command::Stop { session_id }
            | Command::Remove { session_id }
            | Command::Rename { session_id, .. }
            | Command::Pin { session_id, .. } => session_id.clone(),
            _ => return CommandResult::err("not in this rig"),
        };
        if !mine(sessions, &id) {
            return gone();
        }
        let s = sessions.get_mut(&id).unwrap();
        let out = match c {
            Command::Reply {
                text,
                dialog,
                send_id,
                ..
            } => Self::take(s, text, dialog.as_deref(), send_id.as_deref()),
            Command::Answer {
                dialog,
                answers,
                send_id,
                ..
            } => Self::answer(s, dialog, answers, send_id.as_deref()),
            Command::Transcript {
                before,
                after,
                limit,
                ..
            } => CommandResult {
                transcript: Some(Self::page(s, *before, *after, *limit)),
                ..ok()
            },
            Command::TranscriptWatch { after, .. } => {
                watched
                    .entry((machine.into(), id))
                    .or_insert((*after / 100) as usize);
                ok()
            }
            Command::Prompts { .. } => CommandResult {
                prompts: Some(match &s.at {
                    At::Prompt { id } => vec![PermissionPrompt {
                        id: id.clone(),
                        digest: "d1".into(),
                        tool: "Bash".into(),
                        allowable: true,
                        asked_at: now_ms(),
                        ..Default::default()
                    }],
                    _ => Vec::new(),
                }),
                ..ok()
            },
            Command::AnswerPrompt { prompt, .. } => match &s.at {
                At::Prompt { id } if id == prompt => {
                    s.read_queue(true);
                    ok()
                }
                _ => CommandResult::err(MOVED_ON),
            },
            Command::Stop { .. } => {
                s.at = At::Stopped;
                ok()
            }
            Command::Remove { .. } => {
                sessions.remove(&id);
                ok()
            }
            Command::Rename { name, .. } => {
                s.info.name = name.clone();
                ok()
            }
            Command::Pin { pinned, .. } => {
                s.info.pinned = *pinned;
                ok()
            }
            _ => unreachable!(),
        };
        drop(st);
        self.tell();
        out
    }

    /// What to post of the conversations `machine` was asked to follow.
    fn pushes(&self, machine: &str) -> Vec<(String, TranscriptPush)> {
        let mut st = self.state();
        let State {
            sessions, watched, ..
        } = &mut *st;
        let mut out = Vec::new();
        for ((m, id), told) in watched.iter_mut().filter(|((m, _), _)| m == machine) {
            let Some(s) = sessions.get(id).filter(|s| s.machine == *m && !s.away) else {
                continue;
            };
            if s.rows.len() > *told {
                out.push((
                    id.clone(),
                    TranscriptPush {
                        entries: s.rows[*told..].to_vec(),
                        after: s.rows.len() as u64 * 100,
                        ..Default::default()
                    },
                ));
                *told = s.rows.len();
            }
        }
        out
    }

    /// Its agent started again: it follows nothing any more until it is asked to.
    pub(crate) fn forget_watches(&self, machine: &str) {
        self.state().watched.retain(|(m, _), _| m != machine);
    }

    pub(crate) fn watches(&self, machine: &str, id: &str) -> bool {
        self.state()
            .watched
            .contains_key(&(machine.to_owned(), id.to_owned()))
    }
}

/// The agent of a made-up machine, until it is dropped.
pub(crate) struct Machine {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Machine {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct Link {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Link {
    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
    }

    async fn report(&self, r: &MachineReport) -> bool {
        let sent = self
            .req(reqwest::Method::POST, "/fleet/v1/report")
            .json(r)
            .send()
            .await;
        sent.is_ok_and(|r| r.status().is_success())
    }
}

/// A token of `role` for `name`, got as any client gets one.
pub(crate) async fn join(server: &Server, role: Role, name: &str) -> (reqwest::Client, String) {
    let code = JoinCode::decode(&server.code(role, name)).unwrap();
    let pem = tls::join_trust(&server.base, server.fingerprint())
        .await
        .unwrap();
    let client = tls::pinned_client(&pem).unwrap();
    let v: Value = client
        .post(format!("{}/fleet/v1/join", server.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .json(&json!({"code": code.code}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (client, v["token"].as_str().unwrap().to_owned())
}

pub(crate) async fn machine(server: &Server, world: &Arc<World>, name: &str) -> Machine {
    let (client, token) = join(server, Role::Machine, name).await;
    let link = Link {
        client,
        base: server.base.clone(),
        token,
    };
    assert!(link.report(&world.report(name)).await);
    let (world, name) = (world.clone(), name.to_owned());
    let task = tokio::spawn(async move {
        tokio::join!(
            reports(&link, &world, &name),
            commands(&link, &world, &name),
            conversations(&link, &world, &name)
        );
    });
    Machine { task }
}

async fn reports(link: &Link, world: &World, name: &str) {
    loop {
        // An agent tells of a change at once, and of all there is now and then.
        let _ = tokio::time::timeout(Duration::from_millis(1000), world.changed.notified()).await;
        if !world.state().silent.contains(name) {
            link.report(&world.report(name)).await;
        }
    }
}

async fn conversations(link: &Link, world: &World, name: &str) {
    loop {
        tokio::time::sleep(Duration::from_millis(60)).await;
        if world.state().silent.contains(name) {
            continue;
        }
        for (id, push) in world.pushes(name) {
            let path = format!("/fleet/v1/transcript/{id}");
            let _ = link
                .req(reqwest::Method::POST, &path)
                .json(&push)
                .send()
                .await;
        }
    }
}

async fn commands(link: &Link, world: &Arc<World>, name: &str) {
    let mut ack: Vec<String> = Vec::new();
    let mut done: BTreeSet<String> = BTreeSet::new();
    loop {
        if world.state().silent.contains(name) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        let path = format!("/fleet/v1/commands?wait=1&ack={}", ack.join(","));
        let got = match link.req(reqwest::Method::GET, &path).send().await {
            Ok(r) if r.status().is_success() => r.json::<Vec<QueuedCommand>>().await.ok(),
            _ => None,
        };
        let Some(got) = got else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        ack = got.iter().map(|q| q.id.clone()).collect();
        for q in got.into_iter().filter(|q| done.insert(q.id.clone())) {
            let r = world.serve(name, &q.command);
            let lost = !matches!(
                q.command,
                Command::Transcript { .. } | Command::TranscriptWatch { .. }
            ) && world.state().lose_result.remove(name);
            if !lost {
                let path = format!("/fleet/v1/commands/{}/result", q.id);
                let _ = link.req(reqwest::Method::POST, &path).json(&r).send().await;
            }
        }
    }
}
