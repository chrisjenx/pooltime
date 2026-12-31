//! `list_close_dialog`: an assistant closes the question dialog of a session of its own project as no
//! longer needed. The session goes on, and reads that this is no answer of its user's
//! ([`crate::fleet::dialog::closed`]). And the note of a view that its owner began to answer one, which
//! keeps it theirs. Logs never carry what was asked, or why it was closed.
//!
//! It is for question dialogs alone: a permission prompt or a plan is only the owner's. Every doubt
//! leaves the dialog open.

use std::time::Instant;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use pooltime_plugin::OpenQuestion;
use serde::Deserialize;
use serde_json::{json, Value};

use super::fleet_mcp::{find_session, text, tool_error};
use super::list_tools::{self, Assistant};
use super::words::MAX_ID;
use super::{ApiError, Shared};
use crate::fleet::claude::peek::redact;
use crate::fleet::dialog;
use crate::fleet::list::closing::Closing;
use crate::fleet::proto::{
    capability, Command, CommandResult, FleetSession, ANSWERED_FIRST, ANSWER_UNSURE, INTERRUPTED,
    MAY_BE_ANSWERED, MOVED_ON, NO_HOOK, OLD_HOOK, STOPPED_FOR_MOVE,
};
use crate::fleet::server::covers::{self, Wait};
use crate::fleet::server::lists::{ListError, ListStore};
use crate::fleet::server::CallError;
use crate::fleet::stall;
use crate::util::now_ms;

pub(super) const NAME: &str = "list_close_dialog";

/// Characters of a reason.
const MAX_WHY: usize = 300;
/// Characters kept of what a dialog asked.
const MAX_ASKED: usize = 300;

pub(super) fn tool() -> Value {
    list_tools::tool(
        NAME,
        "Close the question dialog (AskUserQuestion) that a session of your project has open, when its question is over: the work it is about was dropped, or something else settled it. The session goes on, keeps what runs in it, and reads that you closed it, why, and that it is not your user's answer. Your user sees it on their list. Never to answer for them, to hurry a session on, or for a question they could still want to answer. Call it without `dialog` first: it then only says which dialog is open there and what it asks. Refused for permission prompts and plans, and once your user began to answer.",
        json!({
            "session": { "type": "string", "description": "The session whose dialog it is: its id, its 8-character job id, or its exact name" },
            "dialog": { "type": "string", "description": "The dialog's id, as this tool said it. Left out: nothing is closed, and it says what is open" },
            "why": { "type": "string", "description": "Why nobody needs the answer any more, in one line that your user and the session read" },
        }),
        &["session"],
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    session: String,
    #[serde(default)]
    dialog: Option<String>,
    #[serde(default)]
    why: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Begun {
    session: String,
    dialog: String,
}

/// `POST /fleet/v1/dialogs/begun`: in a view its owner picked or typed something for that dialog. Never
/// what.
pub(super) async fn begun(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<Begun>,
) -> Result<StatusCode, ApiError> {
    super::lists::owner(&state, &headers)?;
    let id = |s: &str| !s.trim().is_empty() && s.len() <= MAX_ID;
    if !id(&req.session) || !id(&req.dialog) {
        let why = "it takes the ids of a session and of its dialog";
        return Err(ApiError::new(StatusCode::BAD_REQUEST, why));
    }
    // By another of its ids: the one it is reported under, as for its answer.
    let named = state.registry().session_named(&req.session, Instant::now());
    let session = named.map_or(req.session, |s| s.info.session_id);
    if !super::words::begun(&state, &session, &req.dialog).await {
        // A view says it again.
        let why = "the fleet server can't note that right now";
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, why));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `text` on one line, up to `max` characters.
fn line(text: &str, max: usize) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &one[..at]),
        None => one,
    }
}

/// Answer a call of the tool, for `who` calls it: `None` is no assistant.
pub(super) async fn call(
    state: &Shared,
    who: Option<Assistant>,
    profile: &str,
    mut args: Value,
) -> Value {
    let Some(me) = who else {
        return tool_error(
            "list_close_dialog is only for the session that is a project's assistant, and this one \
             isn't, as far as the fleet server knows. Nothing was closed.",
        );
    };
    list_tools::mask(&mut args);
    let done = async {
        let args: Args = list_tools::read(args)?;
        let (s, open) = look(state, &me, profile, &args.session).await?;
        match args.dialog {
            None => Ok(says(&s, &open)),
            Some(id) => close(state, me, s, open, (&id, args.why.as_deref())).await,
        }
    };
    match done.await {
        Ok(said) => text(said, false),
        Err(why) => tool_error(why),
    }
}

/// Nothing was done, for sure.
fn refuse<T>(why: impl std::fmt::Display) -> Result<T, String> {
    Err(format!("{why}. Nothing was closed."))
}

fn called(s: &FleetSession) -> String {
    match s.info.name.is_empty() {
        true => s.info.session_id.clone(),
        false => format!("\"{}\"", s.info.name),
    }
}

/// The session `name` and its open question dialog, where `me` may close one of it.
async fn look(
    state: &Shared,
    me: &Assistant,
    profile: &str,
    name: &str,
) -> Result<(FleetSession, OpenQuestion), String> {
    let s = match find_session(state, profile, name) {
        Ok(s) => s,
        Err(e) => return refuse(String::from(e)),
    };
    let its = called(&s);
    if me.session.info.is(&s.info.session_id) {
        return refuse("that is your own session");
    }
    if me.project.is_empty() || s.info.project != me.project {
        return refuse(format!(
            "{its} is no session of your project: only its own project's assistant closes its \
             questions"
        ));
    }
    if covers::wait(&s.info) == Some(Wait::Prompt) {
        return refuse(format!(
            "{its} waits at a permission prompt or a plan, and those are only your user's"
        ));
    }
    let two = matches!((&s.info.dialog, &s.info.dialog_hook), (Some(a), Some(b)) if a != b);
    if s.info.dialogs || two {
        // Nor can a view say of which one its owner began to answer.
        return refuse(format!(
            "{its} may have more than one dialog open: look again later"
        ));
    }
    let Some((s, peek)) = super::answers::peek_session(state, &s.info.session_id).await else {
        return refuse(format!(
            "couldn't look at {its} on {} to see what is open there",
            s.machine
        ));
    };
    let Some(open) = stall::open_dialog(&peek) else {
        return refuse(format!(
            "{its} has no question dialog open now, as far as can be seen"
        ));
    };
    if s.info.dialog_ended && s.info.dialog.as_ref() == Some(&open.tool_use_id) {
        return refuse(format!(
            "the process of {its} ended with that dialog open: tell the session with SendMessage that \
             its question is over"
        ));
    }
    Ok((s, open.clone()))
}

/// What is open there, for the assistant to judge.
fn says(s: &FleetSession, open: &OpenQuestion) -> String {
    let asked = open.questions.iter().map(|q| {
        let options: Vec<_> = q.options.iter().map(|o| line(&o.label, 80)).collect();
        match options.is_empty() {
            true => format!("\n- {}", line(&q.question, 600)),
            false => format!("\n- {} ({})", line(&q.question, 600), options.join(" / ")),
        }
    });
    format!(
        "{} has the dialog {} open:{}\nNothing was closed. To close it as no longer needed, call this \
         again with `dialog` and `why`.",
        called(s),
        open.tool_use_id,
        asked.collect::<String>()
    )
}

async fn close(
    state: &Shared,
    me: Assistant,
    s: FleetSession,
    open: OpenQuestion,
    (id, why): (&str, Option<&str>),
) -> Result<String, String> {
    let its = called(&s);
    let why = why.map(dialog::reason).unwrap_or_default();
    if why.is_empty() || why.chars().count() > MAX_WHY {
        return refuse(format!("`why` takes 1 to {MAX_WHY} characters"));
    }
    if id != open.tool_use_id {
        return refuse(format!(
            "another dialog is open in {its} than the one you name: look at that one first, without \
             `dialog`"
        ));
    }
    // Before anything is noted.
    if !(state.registry()).has_capability(&s.machine, capability::CLOSE_DIALOGS) {
        return refuse(format!(
            "the pooltime on {} can't close a dialog: it needs an update, or answers to dialogs are \
             turned off there (`[dialogs] answers`)",
            s.machine
        ));
    }
    if state.transcripts.watched(&s.info.session_id) {
        return refuse(format!(
            "your user has {its} open in the app right now and may be answering: look again later"
        ));
    }
    let asked: Vec<_> = open.questions.iter().map(|q| q.question.as_str()).collect();
    let closing = Closing {
        session: s.info.session_id.clone(),
        name: redact(&s.info.name),
        dialog: id.to_owned(),
        asked: line(&asked.join(" · "), MAX_ASKED),
        why,
        at: now_ms(),
        sure: false,
    };
    // Its own task: one that goes away leaves no closing that its owner isn't shown right.
    let state = state.clone();
    let task = tokio::spawn(async move { closes(&state, me, &s, closing, open.at).await });
    let failed = |_| Err("the fleet server failed: look whether that dialog is still open".into());
    task.await.unwrap_or_else(failed)
}

/// Run `work` on the lists, off the async threads.
async fn on_lists<T: Send + 'static>(
    state: &Shared,
    work: impl FnOnce(&ListStore) -> Result<T, ListError> + Send + 'static,
) -> Result<T, ListError> {
    let lists = state.lists.clone().ok_or(ListError::Unknown)?;
    let done = tokio::task::spawn_blocking(move || work(&lists)).await;
    done.map_err(|e| ListError::Failed(e.into()))?
}

/// What became of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    Closed,
    /// It was not, for sure.
    Not,
    Unsure,
}

/// Note `closing` on the owner's list, then close it, then note what came of it. `opened`: the dialog.
async fn closes(
    state: &Shared,
    me: Assistant,
    s: &FleetSession,
    closing: Closing,
    opened: Option<u64>,
) -> Result<String, String> {
    let (list, info) = (me.list.clone(), me.session.info.clone());
    let noted = on_lists(state, move |l| {
        l.closing(&list, |id| info.is(id), closing, opened)
    });
    let (closing, again) = match noted.await {
        Ok(noted) => noted,
        Err(e) => return refuse(ApiError::from(e).message()),
    };
    let command = Command::CloseDialog {
        session_id: s.info.session_id.clone(),
        dialog: closing.dialog.clone(),
        why: closing.why.clone(),
    };
    let r = state.call(&s.machine, command, state.settings.command_wait);
    let (ended, why) = outcome(r.await);
    let its = called(s);
    // Of one that was tried before, only that somebody answered it says that it wasn't closed then.
    let note = match ended {
        Ended::Closed => Some(Some(true)),
        Ended::Not if !again || why == ANSWERED => Some(Some(false)),
        Ended::Not => None,
        Ended::Unsure => Some(None),
    };
    let mut kept = true;
    if let Some(is) = note {
        let (list, c) = (me.list, closing);
        kept = on_lists(state, move |l| l.closed(&list, &c, is))
            .await
            .is_ok();
    }
    tracing::info!(session = %s.info.session_id, by = %me.session.info.session_id, ?ended, kept,
        "an assistant closes a dialog");
    match ended {
        Ended::Closed => Ok(format!(
            "The dialog of {its} is closed, and the session goes on. It was told that this is not \
             your user's answer, and your user sees it on their list."
        )),
        Ended::Not if again && why != ANSWERED => Err(format!(
            "{its}: {why}. This try closed nothing, but nobody confirmed what came of an earlier one: look at \
             it again with this tool, without `dialog`."
        )),
        Ended::Not => refuse(format!("{its}: {why}")),
        Ended::Unsure => Err(format!(
            "Not sure whether the dialog of {its} is closed: {why}. Look at it again with this tool, \
             without `dialog`."
        )),
    }
}

const ANSWERED: &str = "that dialog was answered first";

fn outcome(r: Result<CommandResult, CallError>) -> (Ended, &'static str) {
    let r = match r {
        Ok(r) if r.ok => return (Ended::Closed, ""),
        Ok(r) => r,
        Err(CallError::Enqueue(_)) => {
            return (
                Ended::Not,
                "its machine is offline, or can't close a dialog",
            )
        }
        Err(CallError::Timeout) => return (Ended::Unsure, "its machine did not answer"),
    };
    let e = r.error.as_deref().unwrap_or_default();
    match e {
        ANSWERED_FIRST => (Ended::Not, ANSWERED),
        MAY_BE_ANSWERED => (
            Ended::Not,
            "your user may have that session open and be answering: look again later",
        ),
        OLD_HOOK => (
            Ended::Not,
            "that question was asked before pooltime there could close one, so only an answer ends it",
        ),
        NO_HOOK => (
            Ended::Not,
            "nothing of pooltime's waits beside that dialog that could close it",
        ),
        STOPPED_FOR_MOVE => (Ended::Not, "it moves to another machine: look again later"),
        MOVED_ON => (Ended::Not, "that dialog is not open there any more"),
        ANSWER_UNSURE => (Ended::Unsure, "the session did not confirm it"),
        e if e.contains(INTERRUPTED) => (Ended::Unsure, "pooltime there was restarted meanwhile"),
        // Whatever it was, nobody knows how far it got.
        _ => (Ended::Unsure, "its machine could not say"),
    }
}

#[cfg(test)]
mod tests;
