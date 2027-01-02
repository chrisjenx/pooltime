//! `/fleet/v1/lists`: the assistants' lists ([`crate::fleet::server::lists`]) for their owner. Every
//! route here goes through [`owner`]: a joined view or the admin, never a machine (so no session) nor a
//! program that pooltime runs itself.

use std::collections::{BTreeMap, HashSet};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{authorize, setup, ApiError, Shared};
use crate::fleet::claude::peek::redact;
use crate::fleet::list::checks::Fact;
use crate::fleet::list::levels::{Area, Level, Said};
use crate::fleet::list::state::Stood;
use crate::fleet::list::takeover::Files;
use crate::fleet::list::work::number;
use crate::fleet::list::{About, Message, Running, Source, Whole, MAX_TEXT};
use crate::fleet::proto::{capability, valid_github_project, FleetSession, SessionState};
use crate::fleet::server::auth::{Principal, Role};
use crate::fleet::server::lists::{
    asks, listed, runs_on, standing, Head, Known, ListError, ListStore, Wish,
};
use crate::fleet::server::push::watch::needs_input;
use crate::util::now_ms;

/// Characters of a list's title.
const MAX_TITLE: usize = 80;
const MAX_PROJECT: usize = 200;

impl From<ListError> for ApiError {
    fn from(e: ListError) -> ApiError {
        let (status, why) = match e {
            ListError::Unknown => (StatusCode::NOT_FOUND, "there is no such list".into()),
            ListError::Refused(why) => (StatusCode::FORBIDDEN, why),
            ListError::Taken => (
                StatusCode::CONFLICT,
                "that profile has a list for this project already".into(),
            ),
            ListError::Said => (
                StatusCode::CONFLICT,
                "something else was said with that send_id: take a new one".into(),
            ),
            ListError::NotShown => (
                StatusCode::CONFLICT,
                "that isn't just what you were shown: look at it again, and update pooltime here if that \
                 doesn't help"
                    .into(),
            ),
            // As before it had a code: the phone app takes a 409 for a question that changed.
            ListError::Read(why) => return ApiError::new(StatusCode::BAD_REQUEST, why).coded("read"),
            ListError::Bad(why) => (StatusCode::BAD_REQUEST, why),
            // Never what it says: it could be the owner's words.
            ListError::Failed(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the list can't be read or written on the fleet server".into(),
            ),
        };
        ApiError::new(status, why)
    }
}

pub(super) fn bad(why: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, why)
}

/// The owner's own view, or refused.
pub(super) fn owner(state: &Shared, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = authorize(state, headers, Role::View)?;
    match p.is_internal() {
        true => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "an assistant's list is only for its owner's own views",
        )),
        false => Ok(p),
    }
}

/// Run `work` on the lists, off the async threads.
pub(super) async fn with<T: Send + 'static>(
    state: &super::super::FleetState,
    work: impl FnOnce(&ListStore) -> Result<T, ListError> + Send + 'static,
) -> Result<T, ApiError> {
    let Some(lists) = state.lists.clone() else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "this fleet server keeps no lists",
        ));
    };
    let done = tokio::task::spawn_blocking(move || work(&lists)).await;
    let failed = |e: tokio::task::JoinError| ListError::Failed(e.into());
    Ok(done.map_err(failed)??)
}

/// What a list is, without how it was set up: that is said apart ([`setup::shown`]).
fn about_shown(about: &About) -> Value {
    let mut v = json!(about);
    if let Some(o) = v.as_object_mut() {
        o.shift_remove("setup");
    }
    v
}

/// A list as a view gets it: each request with the `stage` it stands at.
fn shown(head: &Head, list: &Whole) -> Value {
    let mut v = json!(head);
    v["about"] = about_shown(&list.about);
    let numbered = |letter: char, all: Vec<(u64, Value)>| -> Map<String, Value> {
        let name = |(n, v)| (format!("{letter}{n}"), v);
        all.into_iter().map(name).collect()
    };
    let messages = list.messages.iter().map(|(n, m)| (*n, json!(m)));
    let requests = list.requests.iter().map(|(n, r)| {
        let mut v = json!(r);
        v["stage"] = json!(list
            .stage(*n)
            .map(|s| json!({"name": s.name, "group": s.group})));
        (*n, v)
    });
    let questions = list.questions.iter().map(|(n, q)| {
        let mut v = json!(q);
        v["open"] = json!(q.open());
        v["answered"] = json!(list.answered(q));
        (*n, v)
    });
    v["questions"] = numbered('Q', questions.collect()).into();
    v["messages"] = numbered('M', messages.collect()).into();
    v["requests"] = numbered('R', requests.collect()).into();
    let changes = list.changes.iter().map(|(n, c)| {
        let mut v = json!(c);
        v["open"] = json!(c.open());
        (*n, v)
    });
    v["changes"] = numbered('C', changes.collect()).into();
    let rules = list.rules.iter().map(|(n, r)| (*n, json!(r)));
    v["rules"] = numbered('L', rules.collect()).into();
    let decisions = list.decisions.iter().map(|(n, d)| (*n, json!(d)));
    v["decisions"] = numbered('D', decisions.collect()).into();
    let own = |f: &Fact| json!({ "check": f.id(), "does": f.does() });
    v["own_checks"] = Fact::ALL.iter().map(own).collect();
    v["areas"] = areas(list);
    v
}

/// Say of each request in `v` where it stands for the owner, with these sessions there
/// ([`crate::fleet::list::stands`]).
fn stand(v: &mut Value, list: &Whole, here: &[FleetSession], now: u64) {
    let session = |id: &str| here.iter().find(|s| s.info.is(id));
    let alive = |id: &str| {
        session(id).is_some_and(|s| !s.info.finished() && s.info.state != SessionState::Failed)
    };
    // Not for what is on its board: it goes on with its work meanwhile.
    let asks = |s: &FleetSession| needs_input(s) || s.info.needs_you.is_some();
    let waits = |id: &str| session(id).is_some_and(|s| s.offline_since.is_none() && asks(s));
    for n in list.requests.keys() {
        v["requests"][format!("R{n}")]["stands"] = list.stands(*n, now, alive, waits);
    }
}

/// Say of each request in `v` the one state it has ([`crate::fleet::list::state`]).
fn add_states(v: &mut Value, states: &BTreeMap<u64, Stood>) {
    for (n, s) in states {
        let its = &mut v["requests"][format!("R{n}")]["stands"];
        if let (Some(o), Value::Object(s)) = (its.as_object_mut(), json!(s)) {
            o.extend(s);
        }
    }
}

/// The areas as their owner is shown them.
pub(super) fn areas(list: &Whole) -> Value {
    Area::ALL.iter().map(|a| area(list, *a)).collect()
}

/// An area with its level and what each level lets the assistant do, in the words that a view shows.
fn area(list: &Whole, a: Area) -> Value {
    let offered = Level::ALL.into_iter().filter_map(|l| {
        let (does, brief) = (a.does(l)?, a.brief(l)?);
        Some(json!({ "level": l, "name": l.name(), "does": does, "brief": brief }))
    });
    let last = list.moved(a);
    json!({
        "area": a,
        "name": a.name(),
        "level": list.level(a),
        "since": last.map(|m| m.at),
        "by": last.map(|m| m.by),
        "limit": list.limit().filter(|_| a == Area::Money).map(|l| l.to_string()),
        "offered": offered.collect::<Vec<_>>(),
        "note": a.note(),
    })
}

/// `GET /fleet/v1/lists`: which lists there are.
pub(super) async fn all(
    State(state): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    owner(&state, &headers)?;
    let now = now_ms();
    let snap = state.snapshot();
    let there = listed(&snap);
    let all = with(&state, move |l| {
        let goes = |a: &About| matches!(a.running, Running::On | Running::Paused);
        // One that can't be read is there all the same.
        let of = |(h, a): (Head, About)| {
            let whole = goes(&a).then(|| {
                let (_, whole) = l.read(&h.id).ok()?;
                let known = l.known(&h.id, &whole, &there, now).ok()?;
                Some((whole, known))
            });
            (h, a, whole.flatten())
        };
        Ok(l.all()?.into_iter().map(of).collect::<Vec<_>>())
    })
    .await?;
    let here: HashSet<String> = {
        let ids = snap.sessions.iter().chain(&snap.offline_sessions);
        let ids = ids.map(|s| &s.info.session_id);
        let reg = state.registry();
        ids.filter(|id| reg.automated(id).is_some())
            .cloned()
            .collect()
    };
    let one = |(head, about, whole): (Head, About, Option<(Whole, Known)>)| {
        let mut v = json!(head);
        v["about"] = about_shown(&about);
        if let Some((whole, known)) = whole {
            // Those that become the owner's when it is turned off.
            let its = whole.its_sessions();
            let mut its: Vec<&String> = its.intersection(&here).collect();
            its.sort();
            v["sessions"] = json!(its);
            let stands = standing(&state, &snap, &head, &whole, &known, now, false);
            v["asks"] = asks(&stands.open);
            v["mark"] = json!(stands.mark);
        }
        if let Some(setup) = setup::in_short(&state, &head, &about, now) {
            v["setup"] = setup;
        }
        v
    };
    let lists: Vec<Value> = all.into_iter().map(one).collect();
    Ok(Json(json!({ "lists": lists })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Make {
    profile: String,
    /// Left out: an assistant of no project.
    #[serde(default)]
    project: String,
    title: String,
}

pub(super) fn title(t: &str) -> Result<String, ApiError> {
    let t = t.trim();
    let fine = !t.is_empty() && t.chars().count() <= MAX_TITLE && !t.contains(char::is_control);
    fine.then(|| redact(t)).ok_or_else(|| {
        bad(format!(
            "a title has 1 to {MAX_TITLE} characters, on one line"
        ))
    })
}

/// `p` as the machines report a session's project: GitHub takes any case of `owner/repo`, they all say
/// it in lower case. A subfolder and a folder's path stay as they are.
fn project(p: &str) -> String {
    let p = p.trim();
    let mut parts = p.splitn(3, '/');
    let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else {
        return p.into();
    };
    let github = format!("{owner}/{repo}").to_lowercase();
    if !valid_github_project(&github) {
        return p.into();
    }
    match parts.next() {
        Some(folder) => format!("{github}/{folder}"),
        None => github,
    }
}

/// `POST /fleet/v1/lists`: make one.
pub(super) async fn make(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(req): Json<Make>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    if !crate::fleet::sync::valid_profile(&req.profile) {
        return Err(bad("that is no profile's id"));
    }
    if req.project.len() > MAX_PROJECT || req.project.contains(char::is_control) {
        return Err(bad("that is no project"));
    }
    let title = title(&req.title)?;
    let (profile, project) = (req.profile, project(&req.project));
    let head = with(&state, move |l| {
        l.make(&profile, &project, &title, now_ms())
    })
    .await?;
    tracing::info!(view = %p.name, list = %head.id, profile = %head.profile, "an assistant's list was made");
    Ok(Json(json!(head)))
}

/// The most that the files of a try-out assistant may be, as they are sent.
const FILES_LIMIT: usize = 32 << 20;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TakeOver {
    files: Files,
    /// The area of a rule (`L3`) whose files don't tell.
    #[serde(default)]
    areas: BTreeMap<String, String>,
    /// Scripts not to propose.
    #[serde(default)]
    without: Vec<String>,
    /// The `digest` of the plan that the owner said yes to. Without it nothing is changed.
    #[serde(default)]
    shown: Option<String>,
}

/// `POST /fleet/v1/lists/take-over`: what taking over the files of a try-out assistant does, and, once
/// the owner said yes to just that, do it.
pub(super) async fn take_over(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let body = axum::body::to_bytes(body, FILES_LIMIT).await.map_err(|_| {
        let most = FILES_LIMIT >> 20;
        let why = format!("the files did not get here whole, or are over {most} MB");
        ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, why)
    })?;
    let read = tokio::task::spawn_blocking(move || serde_json::from_slice::<TakeOver>(&body)).await;
    // Not what serde says: that can have a piece of the text.
    let req = read.ok().and_then(Result::ok).ok_or_else(|| {
        bad(format!(
            "these files are not as this fleet server reads them (at most {} of each thing); it has to \
             have the same pooltime as the computer they come from",
            crate::fleet::list::takeover::MOST
        ))
    })?;
    let files = req.files;
    if !crate::fleet::sync::valid_profile(&files.profile) {
        return Err(bad("the files name no profile"));
    }
    if files.project.len() > MAX_PROJECT || files.project.contains(char::is_control) {
        return Err(bad("the files name no project"));
    }
    let (title, project) = (title(&files.title)?, project(&files.project));
    let who = format!("view {}", p.name);
    let done = with(&state, move |l| {
        let wish = Wish {
            profile: &files.profile,
            project: &project,
            title: &title,
            areas: &req.areas,
            without: &req.without,
            shown: req.shown.as_deref(),
        };
        l.take_over(&files, &wish, &who, now_ms())
    })
    .await?;
    let mut v = json!({
        "plan": done.plan, "digest": done.digest, "new": done.new, "changes": done.changes,
    });
    if let Some((id, rev)) = done.done {
        tracing::info!(view = %p.name, list = %id, "the list of a try-out assistant was taken over");
        v["id"] = json!(id);
        v["rev"] = json!(rev);
    }
    Ok(Json(v))
}

/// `GET /fleet/v1/lists/{id}`: all of it.
pub(super) async fn read(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    owner(&state, &headers)?;
    let now = now_ms();
    let snap = state.snapshot();
    let there = listed(&snap);
    let (head, list, known, machines, from, closed) = with(&state, move |l| {
        let (head, list) = l.read(&id)?;
        let known = l.known(&id, &list, &there, now)?;
        let machines = l.machines(&id, now)?;
        let (from, closed) = (l.taken_from(&id)?, l.closings(&id)?);
        Ok((head, list, known, machines, from, closed))
    })
    .await?;
    let mut v = shown(&head, &list);
    stand(&mut v, &list, &snap.sessions, now);
    let stands = standing(&state, &snap, &head, &list, &known, now, true);
    add_states(&mut v, &stands.states);
    v["counts"] = json!(stands.counts);
    v["mark"] = json!(stands.mark);
    // It takes the registry's lock itself.
    if let Some(s) = setup::shown(&state, &head, &list, now_ms()) {
        v["setup"] = s;
    }
    v["runs_on"] = runs_on(&state, v["project"].as_str().unwrap_or_default()).into();
    let reg = state.registry();
    let machines = machines.into_iter().map(|(name, at)| {
        let sends = reg.has_capability(&name, capability::OWNER_WORDS);
        let runs = reg.has_capability(&name, capability::LIST_CHECKS);
        json!({ "name": name, "heard_at": at, "sends_words": sends, "runs_checks": runs })
    });
    v["machines"] = machines.collect::<Vec<_>>().into();
    if let Some((from, made)) = from {
        v["taken_over"] = json!({ "from": from, "made": made });
    }
    // The sessions' own questions that the assistant closed.
    v["closed"] = json!(closed);
    // The times on it are this server's.
    v["now"] = json!(now_ms());
    Ok(Json(v))
}

/// `DELETE /fleet/v1/lists/{id}`: it and all that is on it.
pub(super) async fn delete(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let p = owner(&state, &headers)?;
    let its = id.clone();
    // A list that can't be read, or is shut, is deleted all the same.
    let gone = setup::session_is_gone(&state, &id).await.unwrap_or(false);
    with(&state, move |l| {
        // Else its session would stay, able to do all, with no list that holds it.
        if let Ok((_, list)) = l.read(&its) {
            if list.about.setup.is_some() && list.about.running != Running::Off {
                let why = "its assistant is not turned off: do that first";
                return Err(ListError::Bad(why.into()));
            }
            setup::refuse_unheld(&list, gone)?;
        }
        l.delete(&its)
    })
    .await?;
    tracing::info!(view = %p.name, list = %id, "an assistant's list was deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// What the owner changes of a list itself; what is left out stays.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Set {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    running: Option<Running>,
    /// With `off`: only as long as its owner has not approved it.
    #[serde(default)]
    unapproved: bool,
    /// The session that is its assistant from now on.
    #[serde(default)]
    assistant: Option<String>,
}

/// `POST /fleet/v1/lists/{id}`: change its title, whether its assistant works, or which session
/// that is.
pub(super) async fn set(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Set>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let new_title = req.title.as_deref().map(title).transpose()?;
    let session = match &req.assistant {
        None => None,
        Some(name) => Some(
            (state.snapshot().sessions.into_iter())
                .find(|s| s.info.is(name))
                .ok_or_else(|| bad("no online machine has that session"))?,
        ),
    };
    if let Some(s) = &session {
        if s.info.read_only {
            let why = "that session is an assistant that can only read: set one up instead";
            return Err(bad(why));
        }
    }
    // It goes on when the view that asks goes away.
    finish(async move { set_now(&state, p, id, req, new_title, session).await }).await
}

/// Run `work` to its end, also when who asked for it is gone.
pub(super) async fn finish<T: Send + 'static>(
    work: impl std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    let failed = |e: tokio::task::JoinError| ListError::Failed(e.into());
    tokio::spawn(work).await.map_err(failed)?
}

async fn set_now(
    state: &Shared,
    p: Principal,
    id: String,
    req: Set,
    new_title: Option<String>,
    session: Option<FleetSession>,
) -> Result<Json<Value>, ApiError> {
    let gone = setup::session_is_gone(state, &id).await?;
    let turned = req.running;
    if turned == Some(Running::Off) && setup::drop_unapproved(state, &id, &p.name).await? {
        return Ok(Json(json!({ "dropped": true })));
    }
    let who = format!("view {}", p.name);
    let its = id.clone();
    let ((), rev) = with(state, move |l| {
        l.change(&its, (&who, "set"), now_ms(), |head, list| {
            if let Some(s) = session {
                if list.about.setup.is_some() && list.about.running != Running::Off {
                    let why = "this list has an assistant that was set up: turn that off first";
                    return Err(ListError::Bad(why.into()));
                }
                setup::refuse_unheld(list, gone)?;
                list.about.setup = None;
                if s.info.profile.as_deref() != Some(head.profile.as_str()) {
                    let why = "that session belongs to another profile than the list";
                    return Err(ListError::Bad(why.into()));
                }
                head.machine = Some(s.machine);
                list.about.assistant = Some(s.info.session_id);
            }
            list.about.title = new_title.unwrap_or_else(|| list.about.title.clone());
            if req.unapproved && list.about.running != Running::SettingUp {
                let why = "it is no longer being set up: it was approved or turned off meanwhile";
                return Err(ListError::Bad(why.into()));
            }
            match req.running {
                Some(to) => list.turn(to).map_err(ListError::Bad),
                None => Ok(()),
            }
        })
    })
    .await?;
    let Some(to) = turned else {
        return Ok(Json(json!({ "rev": rev })));
    };
    // Before its machine is asked, which may take a while.
    setup::note_paused(state).await;
    let done = setup::changed(state, &id, rev).await;
    if to == Running::Off {
        setup::let_go(state, &id).await;
    }
    Ok(Json(done))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Say {
    text: String,
    /// The view's own id for it: sent twice, it is there once.
    send_id: String,
    /// The request (`R12`) that it is about.
    #[serde(default)]
    about: Option<String>,
    /// It says what is missing of that request, which is finished but for them: no yes to it.
    #[serde(default)]
    missing: bool,
}

/// `POST /fleet/v1/lists/{id}/messages`: the owner says something to the assistant.
pub(super) async fn say(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Say>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let text = req.text.trim();
    if text.is_empty() || text.len() > MAX_TEXT {
        return Err(bad(format!(
            "a message has 1 to {} KB of text",
            MAX_TEXT / 1024
        )));
    }
    if req.send_id.is_empty() || req.send_id.len() > 128 {
        return Err(bad("send_id has 1 to 128 characters"));
    }
    let about = req.about.as_deref().map(|r| number('R', r));
    let about = about.transpose().map_err(bad)?;
    if req.missing && about.is_none() {
        return Err(bad("say what it is missing of: `about`"));
    }
    let now = now_ms();
    let said = Message {
        text: redact(text),
        at: now,
        source: Source::Pressed,
        // By view, so that none can take another's id.
        key: Some(format!("view:{}:{}", p.name, req.send_id)),
        session: None,
        session_name: None,
        to: None,
        change: None,
        asked: None,
        picked: false,
        pictures: 0,
        about,
        seen_at: None,
        sorted_at: None,
        read_at: None,
        left_out: Vec::new(),
        more: Map::new(),
    };
    let who = format!("view {}", p.name);
    let ((n, _), rev) = with(&state, move |l| {
        l.change(&id, (&who, "said"), now, |_, list| {
            if let Some(r) = about.filter(|r| !list.requests.contains_key(r)) {
                return Err(ListError::Bad(format!("there is no R{r}")));
            }
            let text = said.text.clone();
            let (n, new) = list.hear(said);
            let kept = &list.messages[&n];
            if kept.text != text || kept.about != about {
                return Err(ListError::Said);
            }
            if let Some(r) = about.filter(|_| req.missing && new) {
                list.say_missing(r, n, now);
            }
            Ok((n, new))
        })
    })
    .await?;
    Ok(Json(json!({ "message": format!("M{n}"), "rev": rev })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Left {
    /// The `now` of the list as they last had it: what came after it they have not seen.
    at: u64,
    /// The messages (`M3`) of which they had in view what became of them.
    #[serde(default)]
    seen: Vec<String>,
}

/// `POST /fleet/v1/lists/{id}/left`: the owner left the list's page.
pub(super) async fn left(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Left>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let seen = req.seen.iter().map(|m| number('M', m));
    let seen = seen.collect::<Result<Vec<u64>, _>>().map_err(bad)?;
    let (who, now) = (format!("view {}", p.name), now_ms());
    let at = req.at.min(now);
    let ((), rev) = with(&state, move |l| {
        l.change(&id, (&who, "left the page"), now, |_, list| {
            // Another view may have left it later.
            list.about.left_at = list.about.left_at.max(Some(at));
            for n in seen {
                let m = list.messages.get_mut(&n);
                if let Some(m) = m.filter(|m| m.sorted_at.is_some_and(|s| s <= at)) {
                    m.seen_at.get_or_insert(at);
                }
            }
            Ok(())
        })
    })
    .await?;
    Ok(Json(json!({ "rev": rev })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answers {
    /// What the owner had before them: [`Question::asks`](crate::fleet::list::Question::asks).
    shown: Value,
    /// Which option, from 1.
    #[serde(default)]
    picked: Option<usize>,
    #[serde(default)]
    words: Option<String>,
}

/// `POST /fleet/v1/lists/{id}/questions/{question}/answer`: the owner answers a question of the
/// assistant's, or changes their answer while the assistant hasn't got it. Refused when it isn't just
/// what they were shown.
pub(super) async fn answer(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, question)): Path<(String, String)>,
    Json(req): Json<Answers>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('Q', &question).map_err(bad)?;
    let words = req.words.as_deref().map(redact);
    if words.as_ref().is_some_and(|w| w.len() > MAX_TEXT) {
        return Err(bad(format!("at most {} KB of text", MAX_TEXT / 1024)));
    }
    let (who, now) = (format!("view {}", p.name), now_ms());
    let ((), rev) = with(&state, move |l| {
        l.change(&id, (&who, "answered"), now, |_, list| {
            let its = list.questions.get(&n);
            if its.is_some_and(|q| q.asks() != req.shown) {
                return Err(ListError::NotShown);
            }
            let own = words.as_deref();
            let was_read = its.is_some_and(|q| q.taken_at.is_some() && q.settled_at.is_none());
            let done = list.answer(n, req.picked, own, Source::Pressed, now);
            done.map_err(match was_read {
                true => ListError::Read,
                false => ListError::Bad,
            })
        })
    })
    .await?;
    Ok(Json(json!({ "rev": rev })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnswersChange {
    /// What the owner had before them: [`Change::asks`](crate::fleet::list::levels::Change::asks).
    shown: Value,
    said: Said,
    #[serde(default)]
    words: Option<String>,
}

/// `POST /fleet/v1/lists/{id}/changes/{change}/answer`: the owner's yes or no to something the
/// assistant proposed. Refused when it isn't just what they were shown.
pub(super) async fn answer_change(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, change)): Path<(String, String)>,
    Json(req): Json<AnswersChange>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('C', &change).map_err(bad)?;
    let words = req.words.as_deref().map(redact);
    if words.as_ref().is_some_and(|w| w.len() > MAX_TEXT) {
        return Err(bad(format!("at most {} KB of text", MAX_TEXT / 1024)));
    }
    let work = move |list: &mut Whole, view: &str, now| {
        if (list.changes.get(&n)).is_some_and(|c| !c.was_shown(&req.shown, req.said)) {
            return Err(ListError::NotShown);
        }
        if req.said == Said::Yes && (list.changes.get(&n)).is_some_and(|c| c.is_being_read(now)) {
            let why = "an automatic check still reads it: wait for what that says";
            return Err(ListError::Bad(why.into()));
        }
        let done = list.answer_change(n, req.said, words.as_deref(), view, now);
        done.map_err(ListError::Bad)
    };
    let deed = match req.said {
        Said::Yes => "said yes",
        _ => "said no",
    };
    pressed(&state, p, id, deed, work).await
}

/// Change list `id` as its owner pressed in the view `p`.
async fn pressed(
    state: &Shared,
    p: Principal,
    id: String,
    deed: &'static str,
    work: impl FnOnce(&mut Whole, &str, u64) -> Result<(), ListError> + Send + 'static,
) -> Result<Json<Value>, ApiError> {
    let now = now_ms();
    let ((), rev) = with(state, move |l| {
        let who = format!("view {}", p.name);
        l.change(&id, (&who, deed), now, |_, list| work(list, &p.name, now))
    })
    .await?;
    Ok(Json(json!({ "rev": rev })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetLevel {
    area: Area,
    level: Level,
    /// The level it was at, and what the new one lets the assistant do, as the owner saw both. To
    /// raise one they have to be right.
    #[serde(default)]
    from: Option<Level>,
    #[serde(default)]
    does: Option<String>,
    /// For money: the most in 30 days, such as `50 €`.
    #[serde(default)]
    limit: Option<String>,
}

/// `POST /fleet/v1/lists/{id}/levels`: the owner sets how much the assistant decides in an area.
pub(super) async fn set_level(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SetLevel>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let work = move |list: &mut Whole, _: &str, now| {
        let shown = req.from.zip(req.does.as_deref());
        let done = list.set_level(req.area, req.level, shown, req.limit.as_deref(), now);
        done.map_err(ListError::Bad)
    };
    pressed(&state, p, id, "set a level", work).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewRule {
    area: Area,
    text: String,
}

/// `POST /fleet/v1/lists/{id}/rules`: the owner says how the assistant is to decide in an area.
pub(super) async fn add_rule(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<NewRule>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let work = move |list: &mut Whole, _: &str, now| {
        let done = list.add_rule(req.area, &redact(&req.text), now);
        done.map(|_| ()).map_err(ListError::Bad)
    };
    pressed(&state, p, id, "made a rule", work).await
}

/// `POST /fleet/v1/lists/{id}/rules/{rule}/end`: a rule holds no longer.
pub(super) async fn end_rule(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, rule)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('L', &rule).map_err(bad)?;
    let work = move |list: &mut Whole, _: &str, now| list.end_rule(n, now).map_err(ListError::Bad);
    pressed(&state, p, id, "removed a rule", work).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EndCheck {
    name: String,
}

/// `POST /fleet/v1/lists/{id}/changes/{change}/back`: the owner takes back their yes to other stages.
pub(super) async fn take_back(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, change)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('C', &change).map_err(bad)?;
    let work =
        move |list: &mut Whole, _: &str, now| list.undo_stages(n, now).map_err(ListError::Bad);
    pressed(&state, p, id, "took the stages back", work).await
}

/// `POST /fleet/v1/lists/{id}/checks/end`: an approved script runs no more.
pub(super) async fn end_check(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<EndCheck>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let work = move |list: &mut Whole, _: &str, now| {
        list.end_check(&req.name, now).map_err(ListError::Bad)
    };
    pressed(&state, p, id, "removed a check", work).await
}

/// `POST /fleet/v1/lists/{id}/decisions/{decision}/undo`: the owner takes back what the assistant
/// decided, or says no to what it announced.
pub(super) async fn undo(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, decision)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('D', &decision).map_err(bad)?;
    let work = move |list: &mut Whole, _: &str, now| list.undo(n, now).map_err(ListError::Bad);
    pressed(&state, p, id, "took back", work).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fine {
    /// What the owner had before them: the request's `press`
    /// ([`Press::shown`](crate::fleet::list::press::Press::shown)).
    shown: Value,
}

/// `POST /fleet/v1/lists/{id}/requests/{request}/close`: the owner says that it is fine. Their own step
/// passes, and where nothing else is left it is closed. Refused when it isn't just what they were shown.
pub(super) async fn close_request(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, request)): Path<(String, String)>,
    Json(req): Json<Fine>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('R', &request).map_err(bad)?;
    let work = move |list: &mut Whole, _: &str, now| match list.say_fine(n, &req.shown, now) {
        true => Ok(()),
        false => Err(ListError::NotShown),
    };
    pressed(&state, p, id, "said it is fine", work).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Nothing {}

/// `POST /fleet/v1/lists/{id}/requests/{request}/reopen`: the owner takes that back, as long as the
/// assistant wasn't told.
pub(super) async fn reopen_request(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, request)): Path<(String, String)>,
    Json(Nothing {}): Json<Nothing>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let n = number('R', &request).map_err(bad)?;
    let work = move |list: &mut Whole, _: &str, _| {
        let told = list.told_fine(n);
        list.unsay_fine(n).map_err(match told {
            true => ListError::Read,
            false => ListError::Bad,
        })
    };
    pressed(&state, p, id, "took back that it is fine", work).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Drop {
    why: String,
}

/// `POST /fleet/v1/lists/{id}/requests/{request}/drop`: the owner doesn't want it any more.
pub(super) async fn drop_request(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, request)): Path<(String, String)>,
    Json(req): Json<Drop>,
) -> Result<Json<Value>, ApiError> {
    let p = owner(&state, &headers)?;
    let (who, now) = (format!("view {}", p.name), now_ms());
    let (_, rev) = with(&state, move |l| {
        l.change(&id, (&who, "dropped"), now, |_, list| {
            let done = list.drop_request(&request, &redact(&req.why), true, now);
            done.map_err(ListError::Bad)
        })
    })
    .await?;
    Ok(Json(json!({ "rev": rev })))
}

#[cfg(test)]
mod tests {
    use std::path::Path as FsPath;
    use std::sync::Arc;
    use std::time::Instant;

    use axum::body::Body;
    use tower::ServiceExt;

    use super::*;
    use crate::fleet::proto::{
        MachineReport, SessionInfo, SessionState, PROTOCOL_VERSION, VERSION_HEADER,
    };
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, JOIN_TTL};
    use crate::fleet::server::{FleetState, Settings};

    fn server(dir: &FsPath) -> Arc<FleetState> {
        let db = dir.join("fleet.db");
        let settings = Settings {
            fleet_db: Some(db.clone()),
            stale_after: std::time::Duration::from_secs(3600),
            ..Settings::default()
        };
        FleetState::new(FleetAuth::open(&db).unwrap(), settings)
    }

    fn token(s: &FleetState, role: Role, name: &str) -> String {
        let url = "https://fleet.example";
        let code = (s.auth)
            .create_join_code(role, name, JOIN_TTL, url, CodeTrust::System)
            .unwrap();
        let code = JoinCode::decode(&code).unwrap().code;
        s.auth.redeem(&code).unwrap().0
    }

    async fn send(
        s: &Arc<FleetState>,
        method: &str,
        path: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let req = axum::http::Request::builder()
            .method(method)
            .uri(format!("/fleet/v1/lists{path}"))
            .header(VERSION_HEADER, PROTOCOL_VERSION)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let r = crate::fleet::server::router(s.clone())
            .oneshot(req)
            .await
            .unwrap();
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    fn shop() -> Value {
        json!({"profile": "claude", "project": "o/shop", "title": "Shop"})
    }

    /// The files of a made-up shop's try-out assistant, its times moved to now: what is long over is left out.
    fn files() -> Value {
        let root = FsPath::new(env!("CARGO_MANIFEST_DIR"));
        let dir = root.join("tests/fixtures/try-out-shop");
        let files = crate::fleet::list::takeover::read::folder(&dir, 0.0);
        let mut v = json!(files.unwrap().files);
        fn later(v: &mut Value, by: f64) {
            match v {
                Value::Number(n) if n.as_f64().is_some_and(|n| n > 1.7e9) => {
                    *v = json!(n.as_f64().unwrap() + by)
                }
                Value::Object(o) => o.values_mut().for_each(|v| later(v, by)),
                Value::Array(a) => a.iter_mut().for_each(|v| later(v, by)),
                _ => {}
            }
        }
        later(&mut v, (now_ms() / 1000) as f64 - 1_798_090_000.0);
        v
    }

    #[tokio::test]
    async fn a_try_outs_files_are_taken_over_only_as_shown() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let phone = token(&s, Role::View, "phone");
        let over = async |body: Value| send(&s, "POST", "/take-over", &phone, body).await;
        let (status, first) = over(json!({"files": files()})).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        assert_eq!(
            (&first["new"], &first["changes"]),
            (&json!(true), &json!(true))
        );
        let none = async || {
            let (_, v) = send(&s, "GET", "", &phone, json!(null)).await;
            v["lists"].as_array().unwrap().len()
        };
        assert_eq!(none().await, 0, "only said, not done");

        // A yes is to these files and this plan.
        let files = files();
        let (_, shown) = over(json!({"files": files})).await;
        let mut other = files.clone();
        other["requests"][0]["words"] = json!("Make the cart");
        for (files, shown) in [(&files, json!("x")), (&other, shown["digest"].clone())] {
            let (status, _) = over(json!({"files": files, "shown": shown})).await;
            assert_eq!(status, StatusCode::CONFLICT);
        }
        assert_eq!(none().await, 0);
        let yes = json!({"files": files, "shown": shown["digest"]});
        let (status, done) = over(yes.clone()).await;
        assert_eq!(status, StatusCode::OK, "{done}");
        let path = format!("/{}", done["id"].as_str().unwrap());
        let (_, list) = send(&s, "GET", &path, &phone, json!(null)).await;
        assert_eq!(
            (&list["project"], &list["profile"]),
            (&json!("acme/shop"), &json!("claude-try"))
        );
        assert_eq!(list["about"]["running"], "setting_up");
        assert_eq!(
            list["requests"]["R1"]["words"],
            "Make the cart button green"
        );
        assert_eq!(list["messages"]["M1"]["source"], "imported");
        for (r, its) in list["requests"].as_object().unwrap() {
            let (at, closed) = (&its["stands"]["at"], its["closed_at"].is_u64());
            assert_eq!(at == "done", closed, "{r} stands at {at}");
            assert!(its["stands"]["line"].is_string());
        }
        assert_eq!(list["taken_over"]["made"], true);

        // Said again, or run again: nothing.
        assert_eq!(over(yes).await.0, StatusCode::CONFLICT, "that plan is done");
        let (_, again) = over(json!({"files": files})).await;
        assert_eq!(
            (&again["new"], &again["changes"]),
            (&json!(false), &json!(false))
        );
        let yes = json!({"files": files, "shown": again["digest"]});
        assert_eq!(over(yes).await.1["rev"], done["rev"]);

        // Deleted, nothing of it is known any more.
        send(&s, "DELETE", &path, &phone, json!(null)).await;
        let (_, anew) = over(json!({"files": files})).await;
        assert_eq!(anew["plan"], shown["plan"]);

        // Too many of a thing, and what doesn't read, is refused without a word of it.
        let mut many = files.clone();
        many["requests"] = json!(vec![json!({}); 5001]);
        let odd = json!({"files": {"title": ["my secret"]}});
        for body in [json!({"files": many}), odd] {
            let (status, v) = over(body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(!v.to_string().contains("secret"), "{v}");
        }

        let mut work = files.clone();
        work["profile"] = json!("claude-work");
        let (status, _) = over(json!({"files": work})).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        work["profile"] = json!("../x");
        let (status, _) = over(json!({"files": work})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// What the phone app reads, written from the types here: change one and this fails until the
    /// fixture and the app's reading of it are in step. `UPDATE_MOBILE_FIXTURES=1` writes it.
    #[test]
    fn the_phone_app_reads_a_list_as_it_is_sent() {
        const T: u64 = 1_796_073_776_760;
        let passed = json!({"by": "session", "proof": "it says so", "at": T});
        let begun = json!({"not started": passed});
        let on = |id: &str, name: &str| json!([{"id": id, "name": name}]);
        let read = |v: Value| -> Map<String, Value> { serde_json::from_value(v).unwrap() };
        fn all<T: serde::de::DeserializeOwned>(v: Map<String, Value>) -> BTreeMap<u64, T> {
            let one = |(k, v): (String, Value)| (k.parse().unwrap(), serde_json::from_value(v));
            v.into_iter()
                .map(one)
                .map(|(k, v)| (k, v.unwrap()))
                .collect()
        }
        let list = Whole {
            about: serde_json::from_value(json!({
                "title": "shop", "assistant": "a1", "running": "on",
                "stages": [
                    {"name": "not started", "group": "waiting"}, {"name": "building", "group": "moving"},
                    {"name": "in review", "group": "moving"}, {"name": "live", "group": "done"},
                ],
            }))
            .unwrap(),
            requests: all(read(json!({
                "1": {"title": "Address step", "words": "Ask for the address first", "asked_at": T,
                    "passed": {"not started": passed, "building": passed}, "who": on("s1", "Shop: address"),
                    "line": "2nd review, one remark left", "line_at": T + 1000, "links": ["https://github.com/example/shop/pull/12"]},
                "2": {"title": "Coupons can be combined", "words": "Let people use two coupons", "asked_at": T,
                    "passed": begun, "who": on("s1", "Shop: address")},
                "3": {"title": "One of its parts", "words": "w", "asked_at": T, "parent": 2, "closed_at": T},
                "4": {"title": "Search by colour", "words": "Search by colour too", "asked_at": T,
                    "passed": begun, "who": on("gone", "Shop: search")},
                "5": {"title": "Gift wrapping", "words": "Offer gift wrapping", "asked_at": T},
                "6": {"title": "Empty cart", "words": "Say something nice there", "asked_at": T,
                    "passed": begun, "who": on("s1", "Shop: address")},
                "7": {"title": "Postcode check", "words": "Check the postcode", "asked_at": T,
                    "closed_at": T + 5, "note": "it is out", "own": "a customer asked for it"},
            }))),
            questions: all(read(json!({
                "1": {"text": "Which line for the empty cart?", "options": [
                        {"label": "Nothing here yet", "text": "Short."}, {"label": "Your cart is empty"}],
                    "pick": 1, "why": "You like it short.", "detail": "Today it says nothing.", "kind": "wording",
                    "pictures": [{"path": "/home/user/shop/1.png", "caption": "Today", "session": "s1"}],
                    "request": 6, "areas": {"look": "all"}, "at": T + 2000},
                "2": {"text": "Delete the 340 test orders?", "options": [{"label": "Delete them for good"}, {"label": "No"}],
                    "kind": "data", "for_good": true, "run": {"text": "shop orders", "on": "mini-1"}, "at": T + 1000},
                "3": {"text": "Old one", "kind": "look", "at": T, "settled_at": T},
            }))),
            ..Whole::default()
        };
        let head = Head {
            id: "l1".into(),
            profile: "claude".into(),
            project: "example/shop".into(),
            machine: Some("mini-1".into()),
            rev: 7,
            made_at: T,
        };
        // Questions on its own board don't keep it from working.
        let board = json!({"title": "b", "waiting": 2, "version": "1", "path": "/b", "live": true});
        let s1 = FleetSession {
            machine: "mini-1".into(),
            info: SessionInfo {
                session_id: "s1".into(),
                state: SessionState::Working,
                board: serde_json::from_value(board).unwrap(),
                ..SessionInfo::default()
            },
            placement: None,
            offline_since: None,
        };
        let mut v = shown(&head, &list);
        stand(&mut v, &list, &[s1], T + 60_000);
        v["now"] = json!(T + 60_000);
        // What the app doesn't read would only make the file change more often.
        let its = v.as_object_mut().unwrap();
        its.retain(|k, _| !["own_checks", "areas"].contains(&k.as_str()));
        let text = serde_json::to_string_pretty(&v).unwrap() + "\n";
        let root = FsPath::new(env!("CARGO_MANIFEST_DIR"));
        let path = root.join("apps/mobile/core/src/commonTest/fixtures/list.json");
        if std::env::var_os("UPDATE_MOBILE_FIXTURES").is_some() {
            std::fs::write(&path, &text).unwrap();
        }
        let there = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            there == text,
            "run UPDATE_MOBILE_FIXTURES=1 cargo test --lib the_phone_app_reads and mend the app"
        );
    }

    #[tokio::test]
    async fn only_the_owners_own_views_reach_any_of_it() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let phone = token(&s, Role::View, "phone");
        let (_, made) = send(&s, "POST", "", &phone, shop()).await;
        let id = made["id"].as_str().unwrap().to_owned();
        let gone = token(&s, Role::View, "old");
        s.auth.revoke("old").unwrap();
        let others = [
            (token(&s, Role::Machine, "m1"), StatusCode::FORBIDDEN),
            (
                s.auth.issue_internal("plugins:x", Role::View).unwrap(),
                StatusCode::FORBIDDEN,
            ),
            (
                s.auth.issue_internal("plugins:y", Role::Admin).unwrap(),
                StatusCode::FORBIDDEN,
            ),
            (gone, StatusCode::UNAUTHORIZED),
        ];
        let one = format!("/{id}");
        let say = format!("/{id}/messages");
        let left = format!("/{id}/left");
        let end = format!("/{id}/checks/end");
        let back = format!("/{id}/changes/C1/back");
        let close = format!("/{id}/requests/R1/close");
        let reopen = format!("/{id}/requests/R1/reopen");
        let missing = json!({"text": "x", "send_id": "2", "about": "R1", "missing": true});
        let calls = [
            ("GET", "", json!(null)),
            ("POST", "", shop()),
            ("GET", one.as_str(), json!(null)),
            ("POST", &one, json!({"title": "Mine"})),
            ("POST", &say, json!({"text": "x", "send_id": "1"})),
            ("POST", &left, json!({"at": 1})),
            ("POST", &end, json!({"name": "live"})),
            ("POST", &back, json!(null)),
            ("POST", &close, json!({"shown": {}})),
            ("POST", &reopen, json!({})),
            ("POST", &say, missing),
            ("POST", "/take-over", json!({"files": files()})),
            // Refused before it is read.
            ("POST", "/take-over", json!("nonsense")),
            ("DELETE", &one, json!(null)),
        ];
        for (who, want) in &others {
            for (method, path, body) in &calls {
                let (status, v) = send(&s, method, path, who, body.clone()).await;
                assert_eq!(status, *want, "{method} {path}");
                assert!(!v.to_string().contains("Shop"));
            }
        }
        let desk = token(&s, Role::Admin, "desk");
        let (status, v) = send(&s, "GET", &one, &desk, json!(null)).await;
        assert_eq!(
            (status, &v["about"]["title"]),
            (StatusCode::OK, &json!("Shop"))
        );
        assert_eq!(v["rev"], 1, "nothing of theirs was taken");
    }

    #[tokio::test]
    async fn what_the_owner_says_is_there_once() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let (phone, desk) = (
            token(&s, Role::View, "phone"),
            token(&s, Role::View, "desk"),
        );
        let (_, made) = send(&s, "POST", "", &phone, shop()).await;
        let path = format!("/{}/messages", made["id"].as_str().unwrap());
        let wish = |id: &str| json!({"text": " Paint it ", "send_id": id});
        for (who, id, want) in [
            (&phone, "1", "M1"),
            (&phone, "1", "M1"),
            (&phone, "2", "M2"),
            (&desk, "1", "M3"),
        ] {
            let (status, v) = send(&s, "POST", &path, who, wish(id)).await;
            assert_eq!((status, &v["message"]), (StatusCode::OK, &json!(want)));
        }
        let (_, v) = send(
            &s,
            "GET",
            &path.replace("/messages", ""),
            &desk,
            json!(null),
        )
        .await;
        let m = &v["messages"]["M1"];
        assert_eq!(
            (&m["text"], &m["source"]),
            (&json!("Paint it"), &json!("pressed"))
        );
        for text in ["  ".to_owned(), "x".repeat(MAX_TEXT + 1)] {
            let body = json!({"text": text, "send_id": "9"});
            let (status, _) = send(&s, "POST", &path, &phone, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        let other = json!({"text": "Burn it", "send_id": "1"});
        assert_eq!(
            send(&s, "POST", &path, &phone, other).await.0,
            StatusCode::CONFLICT
        );
        let key = "ghp_FAKEFAKEFAKE";
        let body = json!({"text": format!("use {key}"), "send_id": "3"});
        let (_, said) = send(&s, "POST", &path, &phone, body).await;
        let (_, v) = send(
            &s,
            "GET",
            &path.replace("/messages", ""),
            &desk,
            json!(null),
        )
        .await;
        let kept = v["messages"][said["message"].as_str().unwrap()].to_string();
        assert!(kept.contains("use ") && !kept.contains(key), "{kept}");
        // Nobody says by themselves where their words come from.
        let body = json!({"text": "x", "send_id": "9", "source": "typed"});
        let (status, _) = send(&s, "POST", &path, &phone, body).await;
        assert!(status.is_client_error());
    }

    #[tokio::test]
    async fn a_list_is_handed_only_to_a_session_of_its_profile() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let phone = token(&s, Role::View, "phone");
        let session = |id: &str, profile: &str| SessionInfo {
            session_id: id.into(),
            profile: Some(profile.into()),
            state: SessionState::Working,
            ..SessionInfo::default()
        };
        let report = MachineReport {
            machine: "m1".into(),
            sessions: vec![session("s1", "claude"), session("s2", "claude-work")],
            ..MachineReport::default()
        };
        s.registry().report("m1", report, Instant::now());
        let (_, made) = send(&s, "POST", "", &phone, shop()).await;
        let path = format!("/{}", made["id"].as_str().unwrap());
        for id in ["s2", "s3"] {
            let (status, _) = send(&s, "POST", &path, &phone, json!({"assistant": id})).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{id}");
        }
        let set = json!({"assistant": "s1", "running": "on"});
        assert_eq!(send(&s, "POST", &path, &phone, set).await.0, StatusCode::OK);
        let (_, v) = send(&s, "GET", &path, &phone, json!(null)).await;
        assert_eq!((&v["machine"], &v["rev"]), (&json!("m1"), &json!(2)));
        assert_eq!(v["about"]["assistant"], "s1");
        assert_eq!(
            (&v["about"]["running"], &v["about"]["title"]),
            (&json!("on"), &json!("Shop"))
        );
    }

    /// What came of a message is seen once its page was left with it in view, and not what came later.
    #[tokio::test]
    async fn a_page_that_is_left_says_what_was_seen() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let phone = token(&s, Role::View, "phone");
        let (_, made) = send(&s, "POST", "", &phone, shop()).await;
        let id = made["id"].as_str().unwrap();
        let path = format!("/{id}");
        let add = |_: &mut Head, l: &mut Whole| {
            let r = json!({"title": "Paint", "words": "paint it", "asked_at": 1});
            l.requests.insert(7, serde_json::from_value(r).unwrap());
            for (n, sorted) in [(1, Some(20)), (2, Some(90)), (3, None)] {
                let m = json!({"text": "x", "at": 1, "source": "pressed", "sorted_at": sorted});
                l.messages.insert(n, serde_json::from_value(m).unwrap());
            }
            l.last.message = 3;
            Ok(())
        };
        let lists = s.lists.clone().unwrap();
        lists.change(id, ("x", "y"), 1, add).unwrap();
        for (at, seen) in [(50, json!(["M1", "M2", "M3", "M9"])), (40, json!([]))] {
            let body = json!({"at": at, "seen": seen});
            let (status, _) = send(&s, "POST", &format!("{path}/left"), &phone, body).await;
            assert_eq!(status, StatusCode::OK);
        }
        let about = |r: &str| json!({"text": "in green", "send_id": r, "about": r});
        let say = format!("{path}/messages");
        let (status, _) = send(&s, "POST", &say, &phone, about("R7")).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(&s, "POST", &say, &phone, about("R8")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (_, v) = send(&s, "GET", &path, &phone, json!(null)).await;
        assert_eq!(v["about"]["left_at"], 50);
        let seen = |m: &str| v["messages"][m]["seen_at"].as_u64();
        assert_eq!((seen("M1"), seen("M2"), seen("M3")), (Some(50), None, None));
        assert_eq!(v["messages"]["M4"]["about"], 7);
        assert!(v["now"].as_u64().unwrap() > 50);
    }

    /// A request with its number and the stage worked out.
    #[tokio::test]
    async fn a_view_gets_the_stage_of_each_request() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let phone = token(&s, Role::View, "phone");
        let (_, made) = send(&s, "POST", "", &phone, shop()).await;
        let id = made["id"].as_str().unwrap();
        let lists = s.lists.clone().unwrap();
        let add = |_: &mut Head, l: &mut Whole| {
            let stage = json!([{"name": "building", "group": "moving"}]);
            l.about.stages = serde_json::from_value(stage).unwrap();
            let r = json!({"title": "Paint", "words": "paint it", "asked_at": 1});
            l.requests.insert(7, serde_json::from_value(r).unwrap());
            Ok(())
        };
        lists.change(id, ("x", "y"), 1, add).unwrap();
        let (_, v) = send(&s, "GET", &format!("/{id}"), &phone, json!(null)).await;
        let want = json!({"name": "building", "group": "moving"});
        assert_eq!(v["requests"]["R7"]["stage"], want);
    }

    #[test]
    fn a_project_is_called_as_the_machines_call_it() {
        for (p, want) in [
            ("O/Shop", "o/shop"),
            (" O/Shop/Apps/Web ", "o/shop/Apps/Web"),
            ("~/Work/Shop", "~/Work/Shop"),
            ("", ""),
        ] {
            assert_eq!(project(p), want);
        }
    }

    #[tokio::test]
    async fn the_work_profile_and_nonsense_get_none() {
        let d = tempfile::tempdir().unwrap();
        let s = server(d.path());
        let phone = token(&s, Role::View, "phone");
        let of = |key: &str, v: &str| {
            let mut b = shop();
            b[key] = json!(v);
            b
        };
        for (body, want) in [
            (of("profile", "claude-work"), StatusCode::FORBIDDEN),
            (of("profile", "../x"), StatusCode::BAD_REQUEST),
            (of("title", " "), StatusCode::BAD_REQUEST),
            (of("project", "a\nb"), StatusCode::BAD_REQUEST),
            (shop(), StatusCode::OK),
            (shop(), StatusCode::CONFLICT),
        ] {
            assert_eq!(
                send(&s, "POST", "", &phone, body.clone()).await.0,
                want,
                "{body}"
            );
        }
        let (_, v) = send(&s, "GET", "", &phone, json!(null)).await;
        assert_eq!(v["lists"].as_array().unwrap().len(), 1);
    }
}
