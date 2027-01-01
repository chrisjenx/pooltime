//! `/fleet/v1/words`: what the owner typed, from the machine whose session it was typed in
//! ([`crate::fleet::words`]), for the list of that session's project. Besides, what this server knows
//! of the words that pass through it ([`crate::fleet::server::lists`]): an answer that a view pressed,
//! and those that another session, a plugin or a command sent. None of it is ever in a log.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;

use super::{authorize, ApiError, Shared};
use crate::fleet::claude::typed::answered;
use crate::fleet::dialog::{DialogAnswer, Shown};
use crate::fleet::proto::{MachineReport, PASSED_ON_HEADER};
use crate::fleet::server::auth::{Principal, Role};
use crate::fleet::server::lists::{Deed, ListError, ListStore, Pressed, Speaker, Told};
use crate::fleet::server::FleetState;
use crate::fleet::words::{Heard, Wanted, MAX_ROWS};
use crate::util::now_ms;

/// Characters of the id of a session or a dialog.
pub(super) const MAX_ID: usize = 200;

/// Run `work` on the lists, where this server keeps any; what fails is only said to have.
async fn quietly<T: Send + 'static>(
    state: &FleetState,
    what: &'static str,
    work: impl FnOnce(&ListStore) -> Result<T, ListError> + Send + 'static,
) -> Option<T> {
    let lists = state.lists.clone()?;
    match tokio::task::spawn_blocking(move || work(&lists)).await {
        Ok(Ok(v)) => Some(v),
        _ => {
            tracing::warn!("{what}: the lists can't be read or written");
            None
        }
    }
}

/// `POST /fleet/v1/words`.
pub(super) async fn heard(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<Heard>,
) -> Result<StatusCode, ApiError> {
    let p = authorize(&state, &headers, Role::Machine)?;
    if req.typed.len() > MAX_ROWS {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {MAX_ROWS} at a time"),
        ));
    }
    let automated = state.registry().automated(&req.session).is_some();
    let Some(lists) = state.lists.clone() else {
        return Err(ListError::Unknown.into());
    };
    let (machine, session) = (p.name.clone(), req.session.clone());
    let done = tokio::task::spawn_blocking(move || {
        let typed = (req.typed, req.now);
        lists.heard(&machine, &session, automated, typed, now_ms())
    });
    let failed = |e: tokio::task::JoinError| ListError::Failed(e.into());
    let new = done.await.map_err(failed)??;
    if new > 0 {
        tracing::info!(machine = %p.name, session = %req.session, new, "an assistant's list has new words");
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Whose words `machine` is to send, of the sessions it just reported.
pub(super) async fn wanted(
    state: &FleetState,
    machine: &str,
    report: &MachineReport,
) -> Vec<Wanted> {
    if state.lists.is_none() {
        return Vec::new();
    }
    let (machine, sessions) = (machine.to_owned(), report.sessions.clone());
    let work = move |l: &ListStore| l.wanted(&machine, &sessions, now_ms());
    quietly(state, "whose words are wanted", work)
        .await
        .unwrap_or_default()
}

/// Whose words a request with the token of `who` brings.
pub(super) fn speaker(who: &Principal, headers: &HeaderMap) -> Speaker {
    match who.is_internal() {
        true => Speaker::Plugin,
        false => match headers.get(PASSED_ON_HEADER).map(|v| v.as_bytes()) {
            None => Speaker::Owner,
            Some(b"plugin") => Speaker::Plugin,
            Some(_) => Speaker::Program,
        },
    }
}

/// Note words before they go to `session` (empty: they start one). Fails where that can't be done and
/// they are not the owner's: they would be taken for theirs.
pub(super) async fn tell(
    state: &FleetState,
    speaker: Speaker,
    session: &str,
    text: &str,
    dialog: Option<&str>,
) -> Result<Option<Told>, ApiError> {
    if speaker == Speaker::Program && !session.is_empty() {
        state.registry().passed_on(session, now_ms());
    }
    if state.lists.is_none() {
        return Ok(None);
    }
    let (session, text) = (session.to_owned(), text.to_owned());
    let dialog = dialog.map(str::to_owned);
    let work = move |l: &ListStore| {
        let deed = Deed {
            session: &session,
            speaker,
            text: &text,
            dialog: dialog.as_deref(),
        };
        l.told(deed, now_ms())
    };
    match quietly(state, "words passed on", work).await {
        Some(told) => Ok(told),
        None if speaker == Speaker::Owner => Ok(None),
        None => Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the fleet server can't note whose words these are right now: nothing was sent",
        )),
    }
}

/// The owner begins to answer `dialog` of `session`, or their answer is on its way: it is theirs, and no
/// assistant closes it any more. Whether that is noted, where there is anything to note.
pub(super) async fn begun(state: &FleetState, session: &str, dialog: &str) -> bool {
    if state.lists.is_none() || dialog.trim().is_empty() || dialog.len() > MAX_ID {
        return true;
    }
    let (session, dialog) = (session.to_owned(), dialog.to_owned());
    let work = move |l: &ListStore| l.begun(&session, &dialog, now_ms());
    quietly(state, "an answer that was begun", work)
        .await
        .is_some()
}

/// The owner's answer to `dialog` of `session` arrived: a try to close it that nobody confirmed did not.
pub(super) async fn landed(state: &FleetState, session: &str, dialog: &str) {
    let (session, dialog) = (session.to_owned(), dialog.to_owned());
    let work = move |l: &ListStore| l.not_closed(&session, &dialog);
    quietly(state, "an answered question", work).await;
}

/// What became of them: `sent` is false where nothing was, for sure.
pub(super) async fn went(state: &FleetState, told: Option<Told>, sent: bool) {
    if let Some(told) = told.filter(|_| !sent) {
        quietly(state, "words not sent", move |l| l.untold(told)).await;
    }
}

/// The session `session` was started with them.
pub(super) async fn started(state: &FleetState, told: Option<Told>, session: String) {
    if let Some(told) = told.filter(|_| !session.is_empty()) {
        quietly(state, "a start", move |l| l.started(told, &session)).await;
    }
}

/// Note the owner's `answers` to what they were `shown`, which `session` has in its `dialog` now.
pub(super) async fn pressed(
    state: &FleetState,
    view: &str,
    session: String,
    dialog: String,
    (answers, shown): (Vec<DialogAnswer>, Vec<Shown>),
) {
    let questions: Vec<_> = shown.iter().map(Shown::question).collect();
    let its = answers.into_iter().filter_map(|a| {
        let q = questions.iter().find(|q| q.question == a.question)?;
        Some((q, a))
    });
    let Some((text, asked, picked)) = answered(&its.collect::<Vec<_>>()) else {
        return;
    };
    let (view, p) = (
        view.to_owned(),
        Pressed {
            session,
            dialog,
            text,
            asked,
            picked,
        },
    );
    quietly(state, "an answer", move |l| l.pressed(&view, p, now_ms())).await;
}

#[cfg(test)]
mod tests;
