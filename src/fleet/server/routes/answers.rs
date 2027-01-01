//! The owner's answers to a session's question dialog, each to its own question: from a view's reply
//! ([`super::view_reply`]) or passed on by another session (`fleet_answer`). Logs never carry what
//! was asked or answered.

use pooltime_plugin::{Peek, Question};

use axum::http::StatusCode;

use super::{ApiError, Shared};
use crate::fleet::claude::peek::HIDDEN;
use crate::fleet::dialog::{self, DialogAnswer};
use crate::fleet::looks;
use crate::fleet::proto::{
    Command, CommandResult, FleetSession, PastedImage, ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER,
    GIVE_UP_MS, INTERRUPTED, MOVED_ON, NOT_AS_SHOWN, NOT_NOW, NO_HOOK, STOPPED_FOR_MOVE,
};
use crate::fleet::server::registry::EnqueueError;
use crate::fleet::server::CallError;

/// The code of a refused answer whose dialog is no longer the one open there.
pub(super) const NOT_OPEN: &str = "moved_on";

/// The code of a refused answer whose dialog had one already.
pub(super) const FIRST: &str = "answered_first";

/// The code of a refusal that passes by itself. Nothing was delivered.
pub(super) const TRY_AGAIN: &str = "try_again";

/// The code of a reply that would be refused every time. Nothing was delivered.
pub(super) const REFUSED: &str = "refused";

/// The code of a refused answer that picks an option with a hidden part.
const HIDDEN_LABEL: &str = "hidden_label";

/// Refuse `answers` that a message can't say.
fn sayable(answers: &[DialogAnswer]) -> Result<(), ApiError> {
    if !dialog::picks_hidden(answers) {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "part of a picked option is hidden here, so the session would not know which is meant: \
         pick it in the session, or answer in your own words",
    )
    .coded(HIDDEN_LABEL))
}

/// The most of a question that a caller may have been shown.
const MAX_SHOWN: usize = 2 * 1024;

/// The one of `all` masked texts that `name` is the unmasked words of; itself where none or several
/// are. Only the session's machine can tell whether the hidden part is the same.
pub(super) fn masked_name<'a>(name: &str, all: impl Iterator<Item = &'a str> + Clone) -> String {
    if all.clone().any(|t| t == name) {
        return name.to_owned();
    }
    let masked = crate::fleet::claude::peek::redact(name);
    let mut same = all.filter(|t| t.contains(HIDDEN) && *t == masked);
    match (same.next(), same.next()) {
        (Some(_), None) => masked,
        _ => name.to_owned(),
    }
}

/// Make each of `names` the name that one of the `questions` of the dialog open in a session at
/// `cwd` has there: a caller may have it shorter, and without the home folder's name. One that fits
/// several stays.
pub(super) fn own_names<'a>(
    cwd: &str,
    questions: &[Question],
    names: impl IntoIterator<Item = &'a mut String>,
) {
    let shown = |q: &Question| {
        let q = looks::from_home(&q.question, cwd);
        match q.len() > MAX_SHOWN {
            true => format!("{}…", &q[..q.floor_char_boundary(MAX_SHOWN)]),
            false => q,
        }
    };
    for name in names {
        if questions.iter().any(|q| q.question == *name) {
            continue;
        }
        let mut same = questions.iter().filter(|q| shown(q) == *name);
        if let (Some(own), None) = (same.next(), same.next()) {
            name.clone_from(&own.question);
        }
    }
}

/// The agent refused a reply or an answer: another dialog was open there ([`Command::Reply`]'s
/// `dialog`).
pub(super) fn moved_on(r: &CommandResult) -> bool {
    !r.ok && r.error.as_deref().is_some_and(|e| e.contains(MOVED_ON))
}

/// Nobody knows whether the session has the reply.
pub(super) fn unsure(r: &CommandResult) -> bool {
    use crate::fleet::claude::reply::REPLY_UNSURE;
    !r.ok
        && (r.error.as_deref()).is_some_and(|e| e.contains(REPLY_UNSURE) || e.contains(INTERRUPTED))
}

/// A reply for a dialog that is not open (any more). Nothing was sent.
pub(super) fn dialog_over() -> ApiError {
    let said = "the session has moved on: what you answered is not open there any more";
    ApiError::new(StatusCode::CONFLICT, said).coded(NOT_OPEN)
}

/// What answers are for, and the reply that says the same.
#[derive(Clone, Copy, Default)]
pub(super) struct Its<'a> {
    pub dialog: &'a str,
    /// As the [`Command::Answer`]'s.
    pub send_id: Option<&'a str>,
    pub tried_ms_ago: Option<u64>,
    pub text: Option<&'a str>,
    pub one_text: bool,
}

/// [`send_answers`], for a view that sends the same as one text too, under its own `send_id`.
/// `false` also when they don't fit the dialog, which that view may show in other words than the
/// session has: the text goes. Not where it would say a label with a hidden part.
pub(super) async fn give_answers(
    state: &Shared,
    machine: &str,
    session_id: &str,
    answers: (&[DialogAnswer], &[PastedImage]),
    its: Its<'_>,
) -> Result<bool, ApiError> {
    let given = match send_answers(state, machine, session_id, answers, its).await {
        Err(e) if e.0 == StatusCode::BAD_REQUEST => Ok(false),
        given => given,
    }?;
    if !given {
        sayable(answers.0)?;
    }
    Ok(given)
}

const ANSWERED_BEFORE: &str =
    "that dialog was answered in the session first: your answer was not used";
const OFFLINE: &str = "the session's machine is offline";
const STOPPED: &str =
    "the session is stopped while it moves to another machine: see what it asks once it runs there";

/// Whether answers were refused before anyone looked for an earlier try of them.
pub(super) fn not_looked_for(e: &ApiError) -> bool {
    e.code() == Some(TRY_AGAIN) && [OFFLINE, STOPPED].contains(&e.message())
}

/// Whether the dialog that an answer was for is over: it had another one, or this one before.
pub(super) fn is_over(e: &ApiError) -> bool {
    e.code() == Some(NOT_OPEN) || e.code() == Some(FIRST)
}

/// Send the owner's `answers` to the open `dialog`, each to its own question, through the hook that
/// waits beside it. `false`: none does, or its machine knows nothing of them, and nothing was sent.
async fn send_answers(
    state: &Shared,
    machine: &str,
    session_id: &str,
    (answers, images): (&[DialogAnswer], &[PastedImage]),
    its: Its<'_>,
) -> Result<bool, ApiError> {
    let command = Command::Answer {
        session_id: session_id.to_string(),
        dialog: its.dialog.to_string(),
        answers: answers.to_vec(),
        images: images.to_vec(),
        send_id: its.send_id.map(str::to_owned),
        tried_ms_ago: its.tried_ms_ago,
        text: (its.tried_ms_ago.and(its.text)).map(str::to_owned),
        one_text: its.one_text,
        shown: None,
    };
    let sent = state.call(machine, command, state.settings.command_wait);
    let try_again = |why: &str| ApiError::new(StatusCode::CONFLICT, why).coded(TRY_AGAIN);
    let r = match sent.await {
        Ok(r) if r.ok => return Ok(true),
        Ok(r) => r,
        Err(CallError::Enqueue(EnqueueError::Unsupported(_))) => return Ok(false),
        Err(CallError::Enqueue(EnqueueError::Offline(_))) => return Err(try_again(OFFLINE)),
        Err(CallError::Timeout) => {
            return Err(ApiError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "the machine did not answer: the answers may not have been delivered",
            ))
        }
    };
    if moved_on(&r) {
        return Err(dialog_over());
    }
    Err(match r.error.as_deref().unwrap_or_default() {
        NO_HOOK => return Ok(false),
        STOPPED_FOR_MOVE => try_again(STOPPED),
        ANSWERED_FIRST => ApiError::new(StatusCode::CONFLICT, ANSWERED_BEFORE).coded(FIRST),
        ANSWER_UNSURE => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the session did not confirm the answers: they may not have been delivered",
        ),
        e if e.starts_with(BAD_ANSWER) => ApiError::new(
            StatusCode::BAD_REQUEST,
            "the session's machine could not fit the answers to that dialog",
        ),
        e if e.contains(INTERRUPTED) => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the machine's agent stopped meanwhile: the answers may not have been delivered",
        ),
        // Where a view keeps the reply; without an id nobody knows what an older agent did.
        e if its.send_id.is_some() && super::passes(e) => {
            try_again("the session can't take an answer right now")
        }
        _ => ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the session did not take the answers",
        ),
    })
}

/// The code of answers that a dialog doesn't take as its owner saw it. Nothing was delivered, now or by
/// an earlier try.
const NOT_SHOWN: &str = "not_as_shown";

/// An answer that was first sent `ago` ms ago, and that nobody is there to be asked about: it may have
/// arrived, but that is not waited for without end.
pub(super) fn gone(ago: u64, why: &str) -> ApiError {
    if ago < GIVE_UP_MS {
        return super::unsure(why);
    }
    let said = format!("nobody can say any more what became of the answer: {why}");
    ApiError::new(StatusCode::CONFLICT, said).coded(NOT_OPEN)
}

/// Send the owner's answers into the very dialog they were `shown`, or nowhere: its machine compares
/// the words with the dialog's own, on every try. There is no way from here to a message.
pub(super) async fn answer_as_shown(
    state: &Shared,
    machine: &str,
    command: Command,
    wait: std::time::Duration,
) -> Result<CommandResult, ApiError> {
    let tried = match command {
        Command::Answer { tried_ms_ago, .. } => tried_ms_ago,
        _ => None,
    };
    let again = tried.is_some();
    let refuse = |why: &str, code| ApiError::new(StatusCode::CONFLICT, why).coded(code);
    let r = match state.call(machine, command, wait).await {
        Ok(r) if r.ok => return Ok(r),
        Ok(r) => r,
        Err(CallError::Enqueue(EnqueueError::Offline(_))) => {
            return Err(match again {
                true => super::unsure(OFFLINE),
                false => refuse(OFFLINE, TRY_AGAIN),
            })
        }
        // An agent that took a try before can be one that takes none now.
        Err(CallError::Enqueue(EnqueueError::Unsupported(_))) => {
            return Err(match tried {
                Some(ago) => gone(ago, "its machine takes no such answer now"),
                None => refuse("its machine can't compare what you were shown", NOT_SHOWN),
            })
        }
        Err(CallError::Timeout) => return Err(super::unsure("the machine did not answer")),
    };
    if moved_on(&r) {
        return Err(dialog_over());
    }
    Err(match r.error.as_deref().unwrap_or_default() {
        ANSWERED_FIRST => refuse(ANSWERED_BEFORE, FIRST),
        STOPPED_FOR_MOVE => match again {
            true => super::unsure(STOPPED),
            false => refuse(STOPPED, TRY_AGAIN),
        },
        NO_HOOK => refuse(
            "nothing waits beside that dialog that could take the answer",
            NOT_SHOWN,
        ),
        e if e.starts_with(NOT_AS_SHOWN) => refuse(
            "the session doesn't ask just what you were shown",
            NOT_SHOWN,
        ),
        e if e.starts_with(BAD_ANSWER) => refuse("this answer can't be taken", REFUSED),
        e if super::passes(e) && !again => {
            refuse("the session can't take an answer right now", TRY_AGAIN)
        }
        _ => super::unsure("the session did not confirm it"),
    })
}

/// Send the owner's answer to what a session asked in its last message ([`Command::ReplyAfter`]).
/// `tried`: it was sent before, first that many ms ago. Its machine refuses for sure only what never arrived.
pub(super) async fn answer_after(
    state: &Shared,
    machine: &str,
    command: Command,
    tried: Option<u64>,
    wait: std::time::Duration,
) -> Result<CommandResult, ApiError> {
    let refuse = |why: &str, code| ApiError::new(StatusCode::CONFLICT, why).coded(code);
    let r = match state.call(machine, command, wait).await {
        Ok(r) if r.ok => return Ok(r),
        Ok(r) => r,
        Err(CallError::Enqueue(EnqueueError::Offline(_))) => {
            return Err(match tried {
                Some(_) => super::unsure(OFFLINE),
                None => refuse(OFFLINE, TRY_AGAIN),
            });
        }
        Err(CallError::Enqueue(EnqueueError::Unsupported(_))) => {
            let why = "its machine takes no answer to a session's text";
            return Err(match tried {
                Some(ago) => gone(ago, why),
                None => refuse(why, NOT_SHOWN),
            });
        }
        Err(CallError::Timeout) => return Err(super::unsure("the machine did not answer")),
    };
    Err(match r.error.as_deref().unwrap_or_default() {
        MOVED_ON => refuse(
            "the session has moved on: what you answered is not the last thing it said any more",
            NOT_OPEN,
        ),
        ANSWERED_FIRST => refuse("that question had another answer first", FIRST),
        NOT_NOW => refuse(NOT_NOW, TRY_AGAIN),
        e if e.starts_with(NOT_AS_SHOWN) => refuse(
            "the session can't take this answer to that message",
            NOT_SHOWN,
        ),
        _ => super::unsure("the session did not confirm it"),
    })
}

/// The online session `session_id` and a quiet peek of it; `None` when it is not online or the
/// peek fails.
pub(super) async fn peek_session(state: &Shared, session_id: &str) -> Option<(FleetSession, Peek)> {
    let s = state
        .snapshot()
        .sessions
        .into_iter()
        .find(|s| s.info.session_id == session_id)?;
    let command = Command::Peek {
        session_id: session_id.to_string(),
        tools: None,
        shown: true,
    };
    match state
        .call_quietly(&s.machine, command, state.settings.command_wait)
        .await
    {
        Ok(r) if r.ok => r.peek.map(|p| (s, p)),
        _ => None,
    }
}

/// The code of an answer that may only go into its dialog, where nothing takes it there.
pub(super) const HOOKLESS: &str = "no_hook";

fn hookless() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, NO_HOOK).coded(HOOKLESS)
}

/// Hand the owner's `answers`, which another session passes on, to the open dialog `id` of `s`:
/// through the hook that waits beside it, as the one text that a dialog of one question takes
/// without one, or not at all ([`HOOKLESS`]).
pub(super) async fn answer_dialog(
    state: &Shared,
    s: &FleetSession,
    id: &str,
    answers: Vec<DialogAnswer>,
) -> Result<(), ApiError> {
    let (state, s, id) = (state.clone(), s.clone(), id.to_owned());
    // Its own task: a caller that goes away doesn't take the answer back.
    let task = tokio::spawn(async move {
        let its = Its {
            dialog: &id,
            one_text: true,
            ..Its::default()
        };
        let answers = (&answers[..], &[][..]);
        match send_answers(&state, &s.machine, &s.info.session_id, answers, its).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(hookless()),
            Err(e) => Err(e),
        }
    });
    task.await.unwrap_or_else(|_| {
        Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the answer failed",
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use axum::body::Body;
    use axum::http::Request;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        capability, MachineReport, SessionInfo, SessionState, PROTOCOL_VERSION, VERSION_HEADER,
    };
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::{FleetState, Settings};

    const ALL: &[&str] = &[
        capability::PEEK,
        capability::REPLY,
        capability::IMAGES,
        capability::STOP,
    ];

    fn fleet(dir: &Path, stale_after: Duration) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        let settings = Settings {
            stale_after,
            ..Settings::default()
        };
        FleetState::new(auth, settings)
    }

    const HOUR: Duration = Duration::from_secs(3600);

    /// A token of `role` for `name`, through a join code as a real client gets one.
    fn token(state: &FleetState, role: Role, name: &str) -> String {
        let code = state
            .auth
            .create_join_code(
                role,
                name,
                JOIN_TTL,
                "https://fleet.example",
                CodeTrust::System,
            )
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        state.auth.redeem(&code).unwrap().0
    }

    /// One request through the whole router; the status and the JSON body (`Null` when empty).
    async fn send(
        state: &Arc<FleetState>,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(path)
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(v) => {
                b = b.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = crate::fleet::server::router(state.clone())
            .oneshot(b.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        (status, v)
    }

    /// Session `s1`, which waits for an answer.
    fn blocked() -> SessionInfo {
        SessionInfo {
            session_id: "s1".into(),
            project: "o/shop".into(),
            state: SessionState::Blocked,
            needs: Some("Which region?".into()),
            ..SessionInfo::default()
        }
    }

    fn machine_report(caps: &[&str], sessions: Vec<SessionInfo>) -> MachineReport {
        MachineReport {
            machine: "m1".into(),
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            sessions,
            ..MachineReport::default()
        }
    }

    /// A machine's agent: takes its queued commands, logs them and answers from `answer`.
    struct Fake {
        log: Arc<Mutex<Vec<Command>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Fake {
        fn commands(&self) -> Vec<Command> {
            self.log.lock().unwrap().clone()
        }
    }

    fn fake(
        state: &Arc<FleetState>,
        answer: impl Fn(&Command) -> CommandResult + Send + Sync + 'static,
    ) -> Fake {
        let log: Arc<Mutex<Vec<Command>>> = Arc::default();
        let (st, l) = (state.clone(), log.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands("m1");
                for q in cmds {
                    l.lock().unwrap().push(q.command.clone());
                    let r = answer(&q.command);
                    st.registry().complete("m1", &q.id, r, Instant::now());
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        Fake { log, task }
    }

    fn ok() -> CommandResult {
        CommandResult {
            ok: true,
            ..CommandResult::default()
        }
    }

    fn two_answers() -> Value {
        json!([{"question": "Which color?", "picked": ["Red"], "note": "not too bright"},
               {"question": "Which fruits?", "picked": ["Apple"], "words": "mango, ripe"}])
    }

    /// Reports `s1`, blocked on that dialog, from a machine that takes answers by question or not.
    fn at_a_dialog(state: &FleetState, able: bool) {
        let mut s = blocked();
        s.dialog_hook = able.then(|| "t1".into());
        let mut caps = ALL.to_vec();
        caps.extend(able.then_some(capability::DIALOG_ANSWERS));
        let r = machine_report(&caps, vec![s]);
        state.registry().report("m1", r, Instant::now());
    }

    const AS_ONE: &str = "Color: Red — not too bright\nFruits: Apple, \"mango, ripe\"";

    /// Posts `body` as a reply to `s1`, which has a dialog open; `answer` is what its machine says to
    /// answers by question, and `reply` to a text. Answers what came back and what was sent.
    async fn replied(
        body: Value,
        able: bool,
        answer: CommandResult,
        reply: CommandResult,
    ) -> (StatusCode, Value, Vec<Command>) {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        at_a_dialog(&state, able);
        let f = fake(&state, move |c| match c {
            Command::Answer { .. } => answer.clone(),
            Command::Reply { .. } => reply.clone(),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let path = "/fleet/v1/sessions/s1/reply";
        let (status, v) = send(&state, "POST", path, &view, Some(body)).await;
        let mut sent = f.commands();
        sent.retain(|c| matches!(c, Command::Answer { .. } | Command::Reply { .. }));
        (status, v, sent)
    }

    fn with_answers() -> Value {
        json!({"text": AS_ONE, "send_id": "a-1", "dialog": "t1", "answers": two_answers()})
    }

    #[tokio::test]
    async fn a_views_reply_answers_the_dialog_by_question() {
        let (status, v, sent) = replied(with_answers(), true, ok(), ok()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(
            (&v["result"]["ok"], &v["machine"]),
            (&json!(true), &json!("m1"))
        );
        assert!(
            matches!(&sent[..], [Command::Answer { dialog, answers, send_id: Some(id), .. }]
                if dialog == "t1" && answers.len() == 2 && id == "a-1"),
            "{sent:?}"
        );
    }

    /// No hook waits, the machine knows none, or the view has the questions in other words.
    #[tokio::test]
    async fn a_views_answers_go_as_text_where_they_cant_go_by_question() {
        let misfit = format!("{BAD_ANSWER}: a picked label is not one of its question's");
        for (able, why) in [(true, NO_HOOK), (false, ""), (true, &misfit)] {
            let mut body = with_answers();
            body["tried_ms_ago"] = json!(700);
            let (status, v, sent) = replied(body, able, CommandResult::err(why), ok()).await;
            assert_eq!(status, StatusCode::OK, "{why}: {v}");
            assert_eq!(v["result"]["ok"], true);
            let want = Command::Reply {
                session_id: "s1".into(),
                text: AS_ONE.into(),
                images: vec![],
                dialog: Some("t1".into()),
                send_id: Some("a-1".into()),
                tried_ms_ago: Some(700),
            };
            assert_eq!(sent.last(), Some(&want), "{why}");
            assert_eq!(sent.len(), 1 + usize::from(able));
        }
    }

    #[tokio::test]
    async fn a_views_reply_to_a_dialog_that_is_over_says_so_with_a_code() {
        use crate::fleet::proto::MOVED_ON;
        let text = json!({"text": "Red", "dialog": "t1"});
        for (body, answer, reply, code) in [
            (with_answers(), ANSWERED_FIRST, "", "answered_first"),
            (with_answers(), MOVED_ON, "", "moved_on"),
            (with_answers(), NO_HOOK, MOVED_ON, "moved_on"),
            (text, "", MOVED_ON, "moved_on"),
        ] {
            let (answer, reply) = (CommandResult::err(answer), CommandResult::err(reply));
            let (status, v, _) = replied(body, true, answer, reply).await;
            assert_eq!(
                (status, &v["code"]),
                (StatusCode::CONFLICT, &json!(code)),
                "{v}"
            );
        }
        // Nobody knows whether they arrived: sent again, they are looked for.
        let unsure = CommandResult::err(ANSWER_UNSURE);
        let (status, _, sent) = replied(with_answers(), true, unsure, ok()).await;
        assert_eq!((status, sent.len()), (StatusCode::GATEWAY_TIMEOUT, 1));
        // A hidden label as a text would name no option.
        let mut hidden = with_answers();
        hidden["answers"][0]["picked"] = json!(["Use •••"]);
        let no = CommandResult::err(NO_HOOK);
        let (status, v, _) = replied(hidden, true, no, ok()).await;
        assert_eq!(
            (status, &v["code"]),
            (StatusCode::CONFLICT, &json!("hidden_label"))
        );
    }

    /// Sent before as a text, which is in the dialog now: only the machine knows.
    #[tokio::test]
    async fn a_views_answers_sent_again_are_asked_for_as_text_too() {
        let mut body = with_answers();
        body["tried_ms_ago"] = json!(700);
        let first = || CommandResult::err(ANSWERED_FIRST);
        let (status, v, sent) = replied(body.clone(), true, first(), ok()).await;
        assert_eq!((status, sent.len()), (StatusCode::OK, 2), "{v}");
        let no = CommandResult::err(crate::fleet::proto::MOVED_ON);
        let (status, v, _) = replied(body, true, first(), no).await;
        assert_eq!(
            (status, &v["code"]),
            (StatusCode::CONFLICT, &json!("answered_first"))
        );
    }

    /// What passes by itself, and what nobody knows, are told apart from what is refused for good.
    #[tokio::test]
    async fn a_view_is_told_when_to_send_a_reply_again() {
        use crate::fleet::claude::{lock, reply::REPLY_UNSURE};
        use crate::fleet::proto::{AT_PROMPT, IMAGE_REFUSED, ONLY_THERE};
        lock::set_moving("try-again-test", "mini-1");
        lock::set_move_stopped("try-again-test");
        let moving = lock::refuse_reply_if_stopped(&["try-again-test"]).unwrap_err();
        lock::clear_moving("try-again-test");
        let text = json!({"text": "Go on.", "send_id": "a-1"});
        let err = |why: &str| CommandResult::err(why);
        for (why, status, code) in [
            (moving.to_string(), 409, json!("try_again")),
            (AT_PROMPT.into(), 409, json!("try_again")),
            (
                "could not send the reply: starting (gave up waiting for the session)".into(),
                409,
                json!("try_again"),
            ),
            (format!("no answer; {REPLY_UNSURE}"), 504, Value::Null),
            (
                format!("{INTERRUPTED} (the agent stopped)"),
                504,
                Value::Null,
            ),
            // For good: the same again would be refused again.
            (
                format!("{IMAGE_REFUSED}: image #1 is a .sh"),
                409,
                json!("refused"),
            ),
            (ONLY_THERE.into(), 409, json!("refused")),
            (
                "its folder is gone. Make it again on the session's machine, then try again: \
                 mkdir -p '/r/app'"
                    .into(),
                409,
                json!("refused"),
            ),
            // For good, as far as anyone knows.
            ("the service refused it".into(), 200, Value::Null),
        ] {
            let (got, v, _) = replied(text.clone(), true, ok(), err(&why)).await;
            assert_eq!((got.as_u16(), &v["code"]), (status, &code), "{why}: {v}");
            // A view that sends no id is answered as it was.
            let (got, _, _) = replied(json!({"text": "Go on."}), true, ok(), err(&why)).await;
            assert_eq!(got, StatusCode::OK);
        }
        let mut again = with_answers();
        again["tried_ms_ago"] = json!(5);
        let stopped = || err(STOPPED_FOR_MOVE);
        let (status, _, _) = replied(again, true, stopped(), ok()).await;
        assert_eq!(
            status,
            StatusCode::GATEWAY_TIMEOUT,
            "it may have it already"
        );
        let (status, v, sent) = replied(with_answers(), true, stopped(), ok()).await;
        assert_eq!(
            (status, &v["code"]),
            (StatusCode::CONFLICT, &json!("try_again"))
        );
        assert_eq!(sent.len(), 1);
    }

    /// What would be refused every time is not unsure because it was tried before.
    #[tokio::test]
    async fn a_view_that_sends_a_reply_again_hears_what_is_refused_for_good() {
        let mut hidden = with_answers();
        hidden["answers"][0]["picked"] = json!(["Use •••"]);
        hidden["tried_ms_ago"] = json!(5);
        let no = CommandResult::err(NO_HOOK);
        let (status, v, sent) = replied(hidden, true, no, ok()).await;
        assert_eq!(
            (status, &v["code"], sent.len()),
            (StatusCode::CONFLICT, &json!("hidden_label"), 1)
        );
        // An agent that takes no replies.
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        let r = machine_report(&[], vec![blocked()]);
        state.registry().report("m1", r, Instant::now());
        let view = token(&state, Role::View, "phone");
        let body = json!({"text": "Go on.", "send_id": "a-1", "tried_ms_ago": 5});
        let path = "/fleet/v1/sessions/s1/reply";
        let (status, v) = send(&state, "POST", path, &view, Some(body)).await;
        assert_eq!((status, &v["code"]), (StatusCode::CONFLICT, &Value::Null));
        // What its machine says of the answers is no more unsure than of a text.
        let full = "keep replies.json: No space left on device";
        let late = "could not send: starting (gave up waiting for the session)";
        for tried in [false, true] {
            for (why, want) in [
                (full, (409, json!("try_again"))),
                (late, (409, json!("try_again"))),
                ("something broke", (200, Value::Null)),
            ] {
                let mut body = with_answers();
                if tried {
                    body["tried_ms_ago"] = json!(5);
                }
                let r = CommandResult::err(why);
                let (status, v, sent) = replied(body, true, r, ok()).await;
                assert_eq!((status.as_u16(), v["code"].clone()), want, "{why}: {v}");
                assert_eq!(sent.len(), 1);
                if want.0 == 200 {
                    assert_eq!(v["result"]["ok"], false, "{v}");
                }
            }
        }
        // The machine never said: that stays unsure, also the first time.
        let gone = || CommandResult::err(crate::fleet::proto::INTERRUPTED);
        let (status, _, _) = replied(with_answers(), true, gone(), ok()).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    }

    /// The machine the session is on now looks for the text that the one before it may have sent.
    #[tokio::test]
    async fn answers_sent_again_say_since_when_and_what_as_text() {
        let mut body = with_answers();
        body["tried_ms_ago"] = json!(700);
        let (_, _, sent) = replied(body, true, ok(), ok()).await;
        assert!(
            matches!(&sent[..], [Command::Answer { tried_ms_ago: Some(700), text: Some(t), .. }]
                if t == AS_ONE),
            "{sent:?}"
        );
    }

    /// A body that is refused before it is read would be refused again.
    #[tokio::test]
    async fn a_reply_that_is_too_large_is_refused_for_good() {
        let big = "a".repeat((64 << 20) + 1);
        let (status, v, _) = replied(json!({"text": big}), true, ok(), ok()).await;
        assert_eq!(
            (status, &v["code"]),
            (StatusCode::PAYLOAD_TOO_LARGE, &json!("refused"))
        );
    }

    #[tokio::test]
    async fn a_reply_to_a_session_on_a_machine_that_is_away_can_be_sent_again() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), Duration::from_millis(1));
        at_a_dialog(&state, true);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let view = token(&state, Role::View, "phone");
        let body = json!({"text": "Go on.", "send_id": "a-1"});
        let path = "/fleet/v1/sessions/s1/reply";
        let (status, v) = send(&state, "POST", path, &view, Some(body)).await;
        assert!(status.is_client_error());
        assert_eq!(v["code"], "try_again", "{v}");
        // One sent before may have arrived then.
        let body = json!({"text": "Go on.", "send_id": "a-1", "tried_ms_ago": 5});
        let (status, _) = send(&state, "POST", path, &view, Some(body)).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    }

    #[tokio::test]
    async fn a_replys_id_and_answers_are_checked() {
        let long = "a".repeat(65);
        for body in [
            json!({"text": "Go on.", "send_id": ""}),
            json!({"text": "Go on.", "send_id": "a b"}),
            json!({"text": "Go on.", "send_id": "a/b"}),
            json!({"text": "Go on.", "send_id": long}),
            json!({"text": "Red", "answers": two_answers()}),
        ] {
            let (status, v, sent) = replied(body, true, ok(), ok()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
            assert!(sent.is_empty());
        }
        let plain = json!({"text": "Go on.", "send_id": "A-1"});
        let (status, _, sent) = replied(plain, true, ok(), ok()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            matches!(&sent[..], [Command::Reply { send_id: Some(id), dialog: None, .. }] if id == "A-1")
        );
    }

    /// A label with a hidden part goes to the hook alone, where the session's machine fills it in.
    #[tokio::test]
    async fn a_label_with_a_hidden_part_goes_to_the_hook() {
        let mut hidden = with_answers();
        hidden["answers"][0]["picked"] = json!(["Use •••"]);
        let (status, v, sent) = replied(hidden, true, ok(), ok()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(matches!(&sent[..], [Command::Answer { .. }]), "{sent:?}");
    }

    #[test]
    fn a_question_is_found_by_its_name_as_it_was_shown() {
        let ask = |question: String| Question {
            question,
            ..Question::default()
        };
        let named = |questions: &[Question], name: &str| {
            let mut name = name.to_owned();
            own_names("/Users/me/shop", questions, [&mut name]);
            name
        };
        // Shortened, or without the home folder's name.
        let long = format!("Which color? {}", "é".repeat(20_000));
        let cut = format!("{}…", &long[..long.floor_char_boundary(MAX_SHOWN)]);
        let path = "Keep /Users/me/shop/a.txt?";
        let all = [ask(long.clone()), ask(path.into())];
        assert_eq!(named(&all, &cut), long);
        assert_eq!(named(&all, "Keep ~/shop/a.txt?"), path);
        for same in [path, "Another one?"] {
            assert_eq!(named(&all, same), same);
        }
        // Two that read the same once cut: it is for neither.
        let two = [ask(format!("{long} 1")), ask(format!("{long} 2"))];
        assert_eq!(named(&two, &cut), cut);
    }

    /// An older view or app still calls them. The refusal is the one it knows from a server whose
    /// Assistant is off, whatever it sends.
    #[tokio::test]
    async fn the_removed_assistants_routes_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        let view = token(&state, Role::View, "phone");
        let admin = token(&state, Role::Admin, "laptop");
        for (method, path, body) in [
            ("GET", "", None),
            ("GET", "/items/1", None),
            ("POST", "/items/1/answer", Some(json!({"text": "B"}))),
            ("POST", "/items/1/ask", None),
            ("POST", "/items/1/looked", Some(json!({"at": 1}))),
            ("POST", "/items/1/undo", None),
            ("POST", "/items/1/wrong", None),
            ("POST", "/items/1/confirm", None),
            ("POST", "/items/1/dismiss", None),
            ("POST", "/items/1/restore", None),
            ("GET", "/projects?profile=default", None),
            ("POST", "/projects/suggestion/dismiss", Some(json!({}))),
            ("PUT", "/settings", Some(json!({"level": "safe"}))),
            ("GET", "/rules?profile=default", None),
            ("POST", "/rules/add", Some(json!({"rule": "x"}))),
            ("GET", "/trackers", None),
            ("POST", "/trackers", Some(json!({}))),
            ("POST", "/pause", Some(json!({"paused": true}))),
            ("GET", "/activity?limit=5", None),
            ("POST", "/sessions/s1/driving", Some(json!("not it"))),
        ] {
            let path = format!("/fleet/v1/assistant{path}");
            for who in [&view, &admin] {
                let (status, v) = send(&state, method, &path, who, body.clone()).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
                assert_eq!(v, json!({"error": "the assistant is off"}), "{path}");
            }
            let (status, _) = send(&state, method, &path, "nobody", body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
        assert!(!d.path().join("assistant").exists());
    }

    #[tokio::test]
    async fn a_reports_answer_names_the_machines_automated_sessions() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        let here = |id: &str| SessionInfo {
            session_id: id.into(),
            ..blocked()
        };
        let other = MachineReport {
            machine: "m2".into(),
            ..machine_report(ALL, vec![here("s3")])
        };
        state.registry().report("m2", other, Instant::now());
        let m = token(&state, Role::Machine, "m1");
        let r = machine_report(ALL, vec![here("s1"), here("s2")]);
        let r = serde_json::to_value(&r).unwrap();
        let post = || send(&state, "POST", "/fleet/v1/report", &m, Some(r.clone()));
        let (_, v) = post().await;
        assert_eq!(v.get("automated"), None, "left out when there are none");
        // As an older agent reads it: no Assistant.
        assert_eq!(v.get("assistant"), None, "{v}");
        assert_eq!(v["update"]["policy"], "server", "{v}");
        for id in ["s2", "s3", "gone"] {
            let tag = Some(crate::fleet::proto::Automated::default());
            state.registry().set_automated(id, tag);
        }
        let (status, v) = post().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["automated"], json!(["s2"]));
    }

    fn as_shown() -> Value {
        let shown = json!([
            {"question": "Which color?", "options": [{"label": "Red", "description": "Warm"}]},
            {"question": "Which fruits?", "multi_select": true, "options": [{"label": "Apple"}]}]);
        let mut body = with_answers();
        body["shown"] = shown;
        body
    }

    /// `body` for `s1` as `who`, whose machine says `answer` to answers (`None`: it knows no `shown`).
    async fn sent_as(
        who: impl FnOnce(&FleetState) -> String,
        body: Value,
        answer: Option<CommandResult>,
    ) -> (StatusCode, Value, Vec<Command>) {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        let mut s = blocked();
        s.dialog_hook = Some("t1".into());
        let mut caps = ALL.to_vec();
        caps.push(capability::DIALOG_ANSWERS);
        caps.extend(answer.is_some().then_some(capability::SHOWN_ANSWERS));
        state
            .registry()
            .report("m1", machine_report(&caps, vec![s]), Instant::now());
        let f = fake(&state, move |_| answer.clone().unwrap_or_else(ok));
        let who = who(&state);
        let path = "/fleet/v1/sessions/s1/reply";
        let (status, v) = send(&state, "POST", path, &who, Some(body)).await;
        (status, v, f.commands())
    }

    fn phone(state: &FleetState) -> String {
        token(state, Role::View, "phone")
    }

    #[tokio::test]
    async fn what_was_shown_goes_to_the_machine_with_the_answers() {
        let (status, v, sent) = sent_as(phone, as_shown(), Some(ok())).await;
        assert_eq!((status, &v["result"]["ok"]), (StatusCode::OK, &json!(true)));
        let [Command::Answer {
            dialog,
            shown: Some(shown),
            send_id,
            text: None,
            one_text: false,
            ..
        }] = &sent[..]
        else {
            panic!("{sent:?}");
        };
        assert_eq!((dialog.as_str(), send_id.as_deref()), ("t1", Some("a-1")));
        assert_eq!(shown[0].options[0].description.as_deref(), Some("Warm"));
        assert!(shown[1].multi_select && !shown[0].multi_select);
    }

    /// Only a view its owner joined says what they were shown: no machine (so no session), and no
    /// program that pooltime runs.
    #[tokio::test]
    async fn only_the_owners_own_view_answers_as_shown() {
        type Who = fn(&FleetState) -> String;
        let who: [(Who, StatusCode); 4] = [
            (|s| token(s, Role::Machine, "m2"), StatusCode::FORBIDDEN),
            (
                |s| s.auth.issue_internal("plugins:x", Role::View).unwrap(),
                StatusCode::FORBIDDEN,
            ),
            (|_| "ptf_nobody".into(), StatusCode::UNAUTHORIZED),
            (|s| token(s, Role::Admin, "desk"), StatusCode::OK),
        ];
        for (who, want) in who {
            let (status, v, sent) = sent_as(who, as_shown(), Some(ok())).await;
            assert_eq!(status, want, "{v}");
            assert_eq!(sent.is_empty(), want != StatusCode::OK, "{sent:?}");
        }
    }

    /// Whatever its machine says, it never becomes a message.
    #[tokio::test]
    async fn what_was_shown_is_never_sent_as_a_message() {
        let odd = format!("{NOT_AS_SHOWN}: an option says something else");
        let bad = format!("{BAD_ANSWER}: its id is another reply's");
        for (says, first, again) in [
            (Some(NO_HOOK), "not_as_shown", "not_as_shown"),
            (Some(&odd), "not_as_shown", "not_as_shown"),
            (Some(&bad), "refused", "refused"),
            (Some(ANSWERED_FIRST), "answered_first", "answered_first"),
            (Some(MOVED_ON), "moved_on", "moved_on"),
            (Some(STOPPED_FOR_MOVE), "try_again", ""),
            (Some(ANSWER_UNSURE), "", ""),
            (Some(INTERRUPTED), "", ""),
            (None, "not_as_shown", ""),
        ] {
            for (ago, code) in [(None, first), (Some(700), again)] {
                let mut body = as_shown();
                body["tried_ms_ago"] = json!(ago);
                let (status, v, sent) = sent_as(phone, body, says.map(CommandResult::err)).await;
                let want = match code {
                    "" => (StatusCode::GATEWAY_TIMEOUT, Value::Null),
                    c => (StatusCode::CONFLICT, json!(c)),
                };
                assert_eq!((status, v["code"].clone()), want, "{says:?} {ago:?}: {v}");
                assert_eq!(sent.len(), usize::from(says.is_some()));
                let answers = |c: &Command| matches!(c, Command::Answer { shown: Some(_), .. });
                assert!(sent.iter().all(answers), "{sent:?}");
            }
        }
    }

    #[tokio::test]
    async fn answers_to_what_was_shown_need_all_that_makes_them_safe() {
        for missing in ["send_id", "dialog", "answers"] {
            let mut body = as_shown();
            body.as_object_mut().unwrap().remove(missing);
            let (status, v, sent) = sent_as(phone, body, Some(ok())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}: {v}");
            assert!(sent.is_empty());
        }
    }

    fn an_answer_after() -> Value {
        json!({"text": "ignored", "send_id": "a-1",
               "after": {"id": "u-1", "line": "Shall I merge #12?"},
               "answers": [{"question": "Shall I merge #12?", "picked": ["Yes"]}]})
    }

    /// Posts `body` as a reply to `s1`, which asked in its text. `says`: its machine's answer, none from
    /// one that is too old.
    async fn said_after(
        who: impl Fn(&FleetState) -> String,
        body: Value,
        says: Option<CommandResult>,
    ) -> (StatusCode, Value, Vec<Command>) {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        let mut caps = ALL.to_vec();
        caps.extend([capability::DIALOG_ANSWERS, capability::SHOWN_ANSWERS]);
        caps.extend(says.is_some().then_some(capability::REPLY_AFTER));
        let r = machine_report(&caps, vec![blocked()]);
        state.registry().report("m1", r, Instant::now());
        let f = fake(&state, move |_| says.clone().unwrap_or_else(ok));
        let who = who(&state);
        let path = "/fleet/v1/sessions/s1/reply";
        let (status, v) = send(&state, "POST", path, &who, Some(body)).await;
        (status, v, f.commands())
    }

    #[tokio::test]
    async fn an_answer_to_a_message_goes_to_its_session_as_just_that() {
        for text in ["ignored", ""] {
            let mut body = an_answer_after();
            body["text"] = json!(text);
            body["tried_ms_ago"] = json!(700);
            let (status, v, sent) = said_after(phone, body, Some(ok())).await;
            assert_eq!((status, &v["result"]["ok"]), (StatusCode::OK, &json!(true)));
            let [Command::ReplyAfter {
                after,
                answer,
                send_id,
                tried_ms_ago: Some(700),
                ..
            }] = &sent[..]
            else {
                panic!("{sent:?}");
            };
            assert_eq!((&*after.id, &*after.line), ("u-1", "Shall I merge #12?"));
            assert_eq!((&*answer.picked[0], &**send_id), ("Yes", "a-1"));
        }
    }

    #[tokio::test]
    async fn only_the_owners_own_view_answers_a_message() {
        type Who = fn(&FleetState) -> String;
        let who: [(Who, StatusCode); 4] = [
            (|s| token(s, Role::Machine, "m2"), StatusCode::FORBIDDEN),
            (
                |s| s.auth.issue_internal("plugins:x", Role::View).unwrap(),
                StatusCode::FORBIDDEN,
            ),
            (|_| "ptf_nobody".into(), StatusCode::UNAUTHORIZED),
            (|s| token(s, Role::Admin, "desk"), StatusCode::OK),
        ];
        for (who, want) in who {
            let (status, v, sent) = said_after(who, an_answer_after(), Some(ok())).await;
            assert_eq!(status, want, "{v}");
            assert_eq!(sent.is_empty(), want != StatusCode::OK, "{sent:?}");
        }
    }

    /// A plugin or a command that uses the owner's own token says that it passes words on.
    #[tokio::test]
    async fn what_is_passed_on_with_the_owners_token_answers_no_message() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), HOUR);
        let mut caps = ALL.to_vec();
        caps.push(capability::REPLY_AFTER);
        let r = machine_report(&caps, vec![blocked()]);
        state.registry().report("m1", r, Instant::now());
        let f = fake(&state, |_| ok());
        let view = token(&state, Role::View, "phone");
        for by in ["plugin", "command", "anything"] {
            let req = Request::builder()
                .method("POST")
                .uri("/fleet/v1/sessions/s1/reply")
                .header(VERSION_HEADER, PROTOCOL_VERSION)
                .header("authorization", format!("Bearer {view}"))
                .header("content-type", "application/json")
                .header(crate::fleet::proto::PASSED_ON_HEADER, by)
                .body(Body::from(an_answer_after().to_string()))
                .unwrap();
            let r = crate::fleet::server::router(state.clone())
                .oneshot(req)
                .await;
            assert_eq!(r.unwrap().status(), StatusCode::FORBIDDEN, "{by}");
        }
        assert!(f.commands().is_empty());
    }

    /// Whatever its machine says, it never becomes any other reply.
    #[tokio::test]
    async fn what_a_machine_says_of_an_answer_to_a_message_is_passed_on() {
        let unfit = format!("{NOT_AS_SHOWN}: the answer is a command");
        for (says, first, again) in [
            (Some(&*unfit), "not_as_shown", "not_as_shown"),
            (Some(MOVED_ON), "moved_on", "moved_on"),
            (Some(ANSWERED_FIRST), "answered_first", "answered_first"),
            (Some(NOT_NOW), "try_again", "try_again"),
            (Some(ANSWER_UNSURE), "", ""),
            (Some(INTERRUPTED), "", ""),
            (Some("anything else"), "", ""),
            (None, "not_as_shown", ""),
        ] {
            for (ago, code) in [(None, first), (Some(700), again)] {
                let mut body = an_answer_after();
                body["tried_ms_ago"] = json!(ago);
                let (status, v, sent) = said_after(phone, body, says.map(CommandResult::err)).await;
                let want = match code {
                    "" => (StatusCode::GATEWAY_TIMEOUT, Value::Null),
                    c => (StatusCode::CONFLICT, json!(c)),
                };
                assert_eq!((status, v["code"].clone()), want, "{says:?} {ago:?}: {v}");
                assert_eq!(sent.len(), usize::from(says.is_some()));
                let its = |c: &Command| matches!(c, Command::ReplyAfter { .. });
                assert!(sent.iter().all(its), "{sent:?}");
            }
        }
    }

    #[tokio::test]
    async fn an_answer_to_a_message_whose_machine_is_away_is_kept() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), Duration::ZERO);
        let caps = [&[capability::REPLY_AFTER], ALL].concat();
        let r = machine_report(&caps, vec![blocked()]);
        state.registry().report("m1", r, Instant::now());
        let who = phone(&state);
        for (ago, want) in [(None, json!("try_again")), (Some(7), Value::Null)] {
            let mut body = an_answer_after();
            body["tried_ms_ago"] = json!(ago);
            let path = "/fleet/v1/sessions/s1/reply";
            let (_, v) = send(&state, "POST", path, &who, Some(body)).await;
            assert_eq!(v["code"], want, "{ago:?}: {v}");
        }
    }

    #[tokio::test]
    async fn an_answer_to_a_message_stands_alone() {
        let with = |k: &str, v: Value| {
            let mut body = an_answer_after();
            body[k] = v;
            body
        };
        let line = "Shall I merge #12?";
        let png = json!([{"id": 1, "ext": "png", "data": "AA=="}]);
        for body in [
            with("dialog", json!("t1")),
            with("dialog", json!("")),
            with("shown", json!([])),
            with("images", png),
            with("send_id", Value::Null),
            with("send_id", json!("a:b")),
            with("answers", json!([])),
            with(
                "answers",
                json!([{"question": "Another?", "picked": ["Yes"]}]),
            ),
            with("answers", json!([{"question": line}])),
            with("answers", json!([{"question": line, "words": " "}])),
            with(
                "answers",
                json!([{"question": line, "picked": ["Yes"], "words": "x"}]),
            ),
            with(
                "answers",
                json!([{"question": line, "picked": ["Yes"], "note": "x"}]),
            ),
            with(
                "answers",
                json!([{"question": line, "picked": ["Yes"]},
                                   {"question": line, "picked": ["No"]}]),
            ),
            with("after", json!({"line": line})),
        ] {
            let (status, v, sent) = said_after(phone, body.clone(), Some(ok())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {v}");
            assert!(sent.is_empty());
        }
    }

    /// Sent again to a machine that doesn't take it any more, or for a session that none has: nobody
    /// knows whether it arrived, and after a while nobody ever will.
    #[tokio::test]
    async fn an_answer_that_nobody_can_ask_about_is_given_up_after_a_while() {
        let long = GIVE_UP_MS;
        for (ago, code) in [(long - 60_000, Value::Null), (long + 1, json!("moved_on"))] {
            let with = |mut body: Value| {
                body["tried_ms_ago"] = json!(ago);
                body
            };
            let (_, v, sent) = said_after(phone, with(an_answer_after()), None).await;
            assert!(v["code"] == code && sent.is_empty(), "{ago}: {v}");
            let (_, v, sent) = sent_as(phone, with(as_shown()), None).await;
            assert!(v["code"] == code && sent.is_empty(), "{ago}: {v}");
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), HOUR);
            let (path, who) = ("/fleet/v1/sessions/s1/reply", phone(&state));
            let body = Some(with(an_answer_after()));
            let (_, v) = send(&state, "POST", path, &who, body).await;
            assert_eq!(v["code"], code, "{ago}: {v}");
        }
    }
}
